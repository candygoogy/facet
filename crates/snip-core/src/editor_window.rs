//! The editor window: a normal window with Windows' own title
//! bar and caption buttons, Mica behind it, the command row and the
//! picture with its drawing, zoom, crop and colour picker.
//!
//! **Look.** The window has `WS_EX_NOREDIRECTIONBITMAP`, its frame extended over the whole
//! client area and DWM's main-window backdrop (`snip_win::apply_mica`); the client area is
//! a paced, premultiplied DirectComposition swap chain, clear where the Mica shows (the
//! command row) and painted elsewhere. Without Mica (before Windows 11 22H2) the client
//! area paints the Mica's base colour itself.
//!
//! **Input.** Presses go through [`Markup`] as on the overlay (`Markup::route_canvas`), in
//! window pixels for the controls and picture pixels for the tools, whatever the zoom. The
//! mouse is captured from a press to its release; losing the capture drops what the press
//! was doing (`Input::Cancel`). The wheel and the zoom slider zoom at once; the zoom
//! buttons, their keys and Fit glide there over [`ZOOM_GLIDE`] ([`ZoomGlide`]), as does
//! the view when the crop tool comes on or goes or an undo changes the crop, while
//! input already uses where they land; a wheel during a glide ends it where it shows and
//! starts from there.
//!
//! **Frames.** Each change marks the window pixels it touched; a frame paints only those
//! and presents them as dirty rectangles (`Target::present_parts`), when the swap chain can
//! take one; otherwise it waits for the display ([`Editor::frame_waits`],
//! [`Editor::on_frame`], driven by Core's loop). Zoom, scroll and size changes paint all.
//!
//! **Clipboard.** Ctrl+C and Copy put the flattened picture (crop and drawing) on the
//! clipboard; once it is there the window says "Copied to clipboard", as Snipping Tool's
//! editor does, and "File saved" after a save: in the toast under its command
//! row, as every message of the window ([`State::show_toast`]): its failures too (a copy,
//! a save, the screenshots folder, the colour picker, the automatic copy), in Snipping
//! Tool's words, never a message box.
//! With `auto_copy_edits` on, each finished edit is copied too, silently ([`AutoCopy`]). The clipboard's thread answers through a list
//! this window reads at its next message, so an answer is never lost to a modal dialog's
//! message loop.
//!
//! Everything here runs on the UI thread; the window reaches its state through a pointer in
//! `GWLP_USERDATA`, as the overlay's do.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::time::{Duration, Instant};

use snip_draw::{Effect, Mods, Style, Tool, default_style};
use snip_geometry::{
    Bitmap, Handle, Layout, Monitor, MonitorId, Point, PointF, Rect, RectF, Region, Size, dip_to_px,
};
use snip_ocr::Done;
use snip_output::save::Replacement;
use snip_output::{ClipTicket, Kind, SaveOutcome};
use snip_render::window::transient::{primary_work_area, work_area_for};
use snip_render::window::{
    frame_client_size, frame_outer_for, frame_scale, mica_or_solid, register_frame_class,
};
use snip_render::{
    Appearing, Backend, Backing, Bar, BarAnimations, BarLooks, BarResponse, BarToast, Behind,
    COMMAND_ROW_DIP, Chip, ColorFormat, ControlId, ControlState, CopiedCheck, CopyFade, CopyFades,
    CropLook, CropMotion, Flattening, FlyoutKind, FlyoutLooks, Highlights, Image, MAGNIFIER_CELLS,
    Magnifier, Motion, PaintList, Painter, Renderer, TEXT_LAYER_REACH_PX, Target, TextMenuItem,
    ToastAnchor, ToastKind, ToastMessage, ToastSide, ToastText, Tooltip, ViewTransform, WordLines,
    bar_appearing, bar_toast, cells_around, chip_tooltip, command_row_min_height,
    command_row_min_width, crop_marks_reach, editor_picker_bar, flatten_image, magnifier,
    measure_toast_text, paint_bar_toast, paint_bar_with, paint_canvas_faded, paint_chip_with,
    paint_command_row, paint_crop_with, paint_flyout_with, paint_list, paint_picture_edge_faded,
    paint_picture_shadow, paint_selection_frame, paint_text_layer_faded, paint_tooltip_tabular,
    paint_tooltip_with, start_flatten_image, toast_gone, toast_leaves, toast_moving, tooltip_above,
    tooltip_for,
};
use snip_settings::{ImageFormat, PickerCopyFormat};
use snip_text::{QR_TEXT_COPIED, Recognised, WordIndex};
use snip_win::{
    CloseChoice, ForegroundGate, ForegroundReplySlot, ForegroundRequest, MovePoint, WinError,
    take_foreground_on_helper,
};
use tracing::{debug, info, warn};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{ClientToScreen, ScreenToClient, ValidateRect};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_CONTROL,
    VK_ESCAPE, VK_RETURN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ClipCursor, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetForegroundWindow,
    GetWindowLongPtrW, HCURSOR, HTCLIENT, IDC_ARROW, IDC_IBEAM, IDC_SIZEALL, IDC_SIZENESW,
    IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, IsIconic, IsWindowVisible, KillTimer, LoadCursorW,
    MINMAXINFO, PostMessageW, SHOW_WINDOW_CMD, SW_HIDE, SW_RESTORE, SW_SHOW, SW_SHOWNA,
    SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOZORDER, SetCursor, SetForegroundWindow, SetTimer,
    SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow, USER_TIMER_MINIMUM, WA_INACTIVE,
    WM_ACTIVATE, WM_APP, WM_CANCELMODE, WM_CAPTURECHANGED, WM_CHAR, WM_CLOSE, WM_CONTEXTMENU,
    WM_DISPLAYCHANGE, WM_DPICHANGED, WM_ENTERSIZEMOVE, WM_ERASEBKGND, WM_EXITSIZEMOVE,
    WM_GETMINMAXINFO, WM_GETOBJECT, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT,
    WM_POWERBROADCAST, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR, WM_SETTINGCHANGE, WM_SIZE,
    WM_SYSCOLORCHANGE, WM_SYSKEYDOWN, WM_THEMECHANGED, WM_TIMER, WS_EX_APPWINDOW,
    WS_EX_NOREDIRECTIONBITMAP, WS_OVERLAPPEDWINDOW,
};
use windows::core::{HSTRING, PCWSTR, w};

use crate::app::CopyEnd;
use crate::compositor_stats;
use crate::editor::{
    ArrowMods, AutoCopy, EditorKey, MAX_ZOOM, ZOOM_STEP, Zoom, canvas_area, centred, clamp_pan,
    crop_handle_at, drag_crop, editor_key, fit_viewport, notches, outer_px, shown_rect,
    window_size, window_title, zoom_at_slider, zoom_slider_position,
};
use crate::frame_trace::{EditorTrace, EditorTraceKind, EditorTraceRow, EditorTrigger};
use crate::markup::{InkTrail, Markup, PointerKind, Route, TipTarget, text_tools_for};
use crate::picker::{BarKey, bar_again, bar_key, copy_format, show_colour};
use crate::scan_state::{self, AfterScan, QuickRedact, ScanState, remove_redactions_at};
use crate::text_actions::{
    DRAG_TO_SELECT, QrClick, TextActions, TextSink, TextState, chip_of, message_text, qr_click,
    qr_hidden, redaction_kind, remove_all_redactions, status_kind,
};
use crate::tool_memory::ToolMemory;
use crate::vblank_guard;
use crate::vrr_pacer::VrrPacer;
use crate::win_input::{
    CopyText, MK_LBUTTON, PendingText, client_point, copy_text_then, key_down, open_address_now,
};

#[cfg(test)]
mod cases_tests;
mod frame;
mod keys;
#[cfg(test)]
mod measure;
mod narrator;
#[cfg(test)]
mod output_tests;
#[cfg(test)]
pub(crate) mod readme_stills;
mod row_copy;
mod scan_glow;
mod sharing;
mod spotlight;
mod unsaved;

const CLASS: PCWSTR = w!("snip editor");
/// Posted by the clipboard's thread and the recognition thread: an answer waits in
/// [`Answers`].
const WM_EDITOR_WAKE: u32 = WM_APP + 0x51;
/// Posted by the foreground helper thread once an off-thread game foreground switch finishes.
const WM_EDITOR_FOREGROUND_DONE: u32 = WM_APP + 0x55;
/// Maximum helper attempts to take foreground over a full-screen game.
const EDITOR_FOREGROUND_RETRIES: u8 = 4;

/// Shared guard deciding how the editor takes foreground around `ShowWindow` / `SW_RESTORE`.
///
/// The full-screen verdict and the verified non-zero HWND travel together (`Option<isize>`)
/// from [`snip_win::full_screen_app_hwnd`], so a switch away from a verified full-screen game
/// (or a transient null foreground) can never target a foreign application or fall back to
/// synchronous takeover.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EditorForegroundDecision {
    /// `ShowWindow` already made the editor the foreground window.
    AlreadyInFront { over_game: bool },
    /// Foreground switched away from the verified pre-show game (or became uncertain): skip
    /// takeover completely so focus is never stolen from a foreign app.
    Skip,
    /// A verified full-screen game owns foreground: acquire foreground on the helper thread
    /// targeting this exact verified game HWND.
    HelperThread { game_hwnd: isize },
    /// Normal desktop window (no full-screen game before or after): synchronous takeover is
    /// safe.
    Sync,
}

pub(crate) fn decide_editor_foreground(
    editor_hwnd: isize,
    fs_before: Option<isize>,
    after_fg: isize,
    fs_after: impl FnOnce() -> Option<isize>,
    live_fg: impl FnOnce() -> isize,
) -> EditorForegroundDecision {
    let fs_before = fs_before.filter(|&h| h != 0 && h != editor_hwnd);
    if after_fg == editor_hwnd {
        return EditorForegroundDecision::AlreadyInFront {
            over_game: fs_before.is_some(),
        };
    }
    if let Some(game_before) = fs_before {
        if after_fg == game_before {
            return EditorForegroundDecision::HelperThread {
                game_hwnd: game_before,
            };
        }
        return EditorForegroundDecision::Skip;
    }
    if let Some(game_after) = fs_after().filter(|&h| h != 0 && h != editor_hwnd) {
        if after_fg == game_after || (after_fg == 0 && live_fg() == game_after) {
            return EditorForegroundDecision::HelperThread {
                game_hwnd: game_after,
            };
        }
        return EditorForegroundDecision::Skip;
    }
    EditorForegroundDecision::Sync
}

/// An in-flight foreground switch queued on the helper thread for an editor opening over a
/// full-screen game.
struct EditorForegroundPending {
    generation: usize,
    expected_foreground: isize,
    before: String,
    since: Instant,
    attempts: u8,
    reply: ForegroundReplySlot,
}

/// Win32 foreground/visibility/clip operations used by [`Editor::open_with`],
/// [`Editor::ask_close`], and [`State::on_foreground_done`]. Tests replace these hooks to
/// exercise the real callers without touching the live desktop.
#[derive(Clone, Copy)]
struct EditorForegroundHooks {
    full_screen_app: fn() -> Option<isize>,
    foreground: fn() -> isize,
    show_window: fn(HWND, SHOW_WINDOW_CMD),
    is_iconic: fn(HWND) -> bool,
    is_visible: fn(HWND) -> bool,
    set_foreground: fn(HWND) -> bool,
    set_focus: fn(HWND),
    free_clip: fn(),
    bring_shown: fn(isize) -> snip_win::front::Shown,
    raise_shown: fn(isize) -> snip_win::front::Raise,
    take_foreground_on_helper: fn(ForegroundRequest) -> bool,
    describe_window: fn(isize) -> String,
}

impl Default for EditorForegroundHooks {
    fn default() -> Self {
        Self {
            full_screen_app: snip_win::full_screen_app_hwnd,
            // SAFETY: plain Win32 query.
            foreground: || unsafe { GetForegroundWindow() }.0 as isize,
            show_window: |hwnd, cmd| {
                // SAFETY: our own editor window on this thread.
                let _ = unsafe { ShowWindow(hwnd, cmd) };
            },
            // SAFETY: plain Win32 query on our own window.
            is_iconic: |hwnd| unsafe { IsIconic(hwnd) }.as_bool(),
            // SAFETY: plain Win32 query on our own window.
            is_visible: |hwnd| unsafe { IsWindowVisible(hwnd) }.as_bool(),
            // SAFETY: our own window on this thread.
            set_foreground: |hwnd| unsafe { SetForegroundWindow(hwnd) }.as_bool(),
            set_focus: |hwnd| {
                // SAFETY: our own foreground window on this thread.
                let _ = unsafe { SetFocus(Some(hwnd)) };
            },
            free_clip: || {
                // SAFETY: releases any active cursor clip once foreground ownership is confirmed.
                let _ = unsafe { ClipCursor(None) };
            },
            bring_shown: snip_win::front::bring_shown,
            raise_shown: snip_win::front::raise_shown,
            take_foreground_on_helper,
            describe_window: snip_win::front::describe_window,
        }
    }
}
/// The tooltip's timer: the pointer has rested on a button for Windows' hover time.
const TOOLTIP_TIMER: usize = 0x534E_4554;
/// The zoom chip's timer: its hold after the last zoom step is over.
const ZOOM_CHIP_TIMER: usize = 0x534E_5A43;
/// How long the zoom chip stays after the last step, as the lens after an arrow key.
const ZOOM_CHIP_HOLD: Duration = Duration::from_millis(800);
/// The zoom chip's bottom, above the canvas's bottom edge, in DIPs.
const ZOOM_CHIP_ABOVE_DIP: f32 = 16.0;
/// The toast's timer: it starts to leave, or it has gone.
const TOAST_TIMER: usize = 0x534E_4341;
/// The check's timer: a copy button's check goes back to Copy's glyph.
const CHECK_TIMER: usize = 0x534E_434B;
/// While the window is hidden until its save ends ([`State::closing`]): looks whether the
/// save's thread ended without its answer coming.
const CLOSING_TIMER: usize = 0x534E_434C;
/// A target may still be unavailable just after the graphics device returns.
const RECOVERY_TIMER: usize = 0x534E_4752;
const RECOVERY_DELAY_MS: u32 = 500;
/// The wheel's timer: no wheel message for [`WHEEL_SETTLE`], the picture is painted with
/// its fine interpolation again.
const WHEEL_TIMER: usize = 0x534E_5748;
/// The automatic copy's timer: looks again whether the graphics card has copied the
/// flattened picture back ([`State::poll_copy`]), while no other message comes.
const COPY_TIMER: usize = 0x534E_4350;
/// The automatic copy held after an edit ([`AUTO_COPY_HOLD`]) goes when it fires.
const AUTO_COPY_TIMER: usize = 0x534E_4148;
/// How long the automatic copy waits after the last finished edit: a run of pen strokes
/// flattens, reads back and encodes once, not once per stroke (a 4K picture costs several
/// ms of this thread and a 33 MB copy each time). A new step restarts the wait; losing the
/// activation (before any paste elsewhere) and closing copy at once.
pub const AUTO_COPY_HOLD: Duration = Duration::from_millis(200);
/// How long after the last wheel message a burst of them is over.
const WHEEL_SETTLE: Duration = Duration::from_millis(120);
/// How many ink chunks each frame after a zoom makes for its new scale, until all shown are
/// made. The zoom's own frames make none: even a few cost 6 to 20 ms a frame at 4K, most of
/// it the graphics driver making room for them (measured 2026-12-24).
const INK_ONCE_SETTLED: usize = 8;
/// How long a zoom from the buttons, their keys or Fit takes to glide to where it lands,
/// on [`snip_render::glide`]: the wheel and the slider stay at once.
const ZOOM_GLIDE: Duration = Duration::from_millis(snip_geometry::design::motion::FAST_MS);

/// A zoom gliding to the window's zoom and pan ([`ZOOM_GLIDE`]): the zoom and pan it
/// started from, and when.
#[derive(Debug, Clone, Copy)]
struct ZoomGlide {
    from: (Zoom, PointF),
    since: Instant,
}

/// The zoom and pan `e` (0.0 to 1.0, eased) of the way from `from` to `to`: about the one
/// window point that shows the same picture point in both (the point the buttons zoom
/// about, or Fit's), the zoom changing at an even rate per frame (geometrically). Only
/// the pan glides when the zoom stays.
fn glide_view(from: (Zoom, PointF), to: (Zoom, PointF), e: f32) -> (Zoom, PointF) {
    let ((z0, p0), (z1, p1)) = (from, to);
    let (f0, f1) = (z0.factor, z1.factor);
    if e >= 1.0 {
        return to;
    }
    let lerp = |a: f32, b: f32| a + (b - a) * e;
    if (f0 - f1).abs() <= f32::EPSILON * f0.max(f1) {
        return (
            z1,
            PointF {
                x: lerp(p0.x, p1.x),
                y: lerp(p0.y, p1.y),
            },
        );
    }
    let f = f0 * (f1 / f0).powf(e);
    // The picture point q with q * f0 + p0 == q * f1 + p1, shown at a == q * f0 + p0.
    let axis = |p0: f32, p1: f32| {
        let q = (p1 - p0) / (f0 - f1);
        q * f0 + p0 - q * f
    };
    (
        Zoom { factor: f },
        PointF {
            x: axis(p0.x, p1.x),
            y: axis(p0.y, p1.y),
        },
    )
}
/// How far a flyout's or the magnifier's shadow paints past its panel, in DIPs.
const SHADOW_REACH_DIP: f32 = 40.0;
/// How far the picture's own shadow and edge paint past it, in DIPs, with room to spare.
const PICTURE_SHADOW_REACH_DIP: f32 = 12.0;

/// `r` rounded to whole pixels, each edge to the nearest.
fn round_px(r: RectF) -> Rect {
    Rect {
        left: r.left.round() as i32,
        top: r.top.round() as i32,
        right: r.right.round() as i32,
        bottom: r.bottom.round() as i32,
    }
}
/// How far round a flyout its acrylic reads what is under it, in DIPs: three standard
/// deviations of its 30-DIP blur.
const ACRYLIC_REACH_DIP: f32 = 90.0;
/// The smallest client height the window may be made, in DIPs.
const MIN_CLIENT_HEIGHT_DIP: f32 = 300.0;
/// How far one wheel notch scrolls the picture, in DIPs (TODO(observe)).
const SCROLL_DIP: f32 = 48.0;
/// The mouse messages' flag for the middle button held (`MK_MBUTTON`, in a feature this
/// crate does not otherwise need).
const MK_MBUTTON: usize = 0x0010;
/// The editor's failures, each a [`ToastKind::Problem`] in its toast, in
/// Snipping Tool's words: "Couldn't save that image." (`ErrorSaving`).
pub(crate) const SAVE_FAILED: &str = "Couldn\u{2019}t save that image.";
/// See [`SAVE_FAILED`]: Save as under a free name found a file that appeared meanwhile.
pub(crate) const SAVE_EXISTS: &str = "Couldn\u{2019}t save: another file already has that name";

/// The problem toast for a failed picture save of `kind`.
pub(crate) fn save_failed_text(kind: snip_win::SaveFailure) -> &'static str {
    if kind == snip_win::SaveFailure::AlreadyExists {
        SAVE_EXISTS
    } else {
        SAVE_FAILED
    }
}
/// See [`SAVE_FAILED`]: `ErrorCopyToClipboard`.
const COPY_FAILED: &str = "Couldn\u{2019}t copy that image.";
/// As the two above, for "Pin to screen".
const PIN_FAILED: &str = "Couldn\u{2019}t pin that image.";
/// See [`SAVE_FAILED`]: `ErrorSomethingWentWrong` (the automatic copy of an
/// edit could not make its picture).
const SOMETHING_WENT_WRONG: &str = "Something went wrong.";
/// See [`SAVE_FAILED`]: `ColorPicker/Error/PickingFailed` (the picker could
/// not read the picture as painted).
const PICKING_FAILED: &str = "Unable to select a colour at this time";
/// See [`SAVE_FAILED`]: `OpenScreenshotFolderErrorTitle` (Core could not open
/// the screenshots folder this window asked for, [`Editor::folder_failed`]).
const FOLDER_FAILED: &str = "Couldn\u{2019}t open screenshots folder";

thread_local! {
    /// The renderer the editor windows opened without one ([`EditorOptions::renderer`])
    /// share, made once (making a device takes long enough to show in the window's
    /// opening). Core gives its own instead, so it never makes this one.
    static RENDERER: RefCell<Option<Rc<Renderer>>> = const { RefCell::new(None) };
}

/// The editors' own renderer ([`RENDERER`]), made now if there is none.
fn own_renderer() -> Result<Rc<Renderer>, WinError> {
    RENDERER.with(|cell| {
        let mut slot = cell.borrow_mut();
        if let Some(r) = slot.as_ref() {
            return Ok(Rc::clone(r));
        }
        let r = Rc::new(Renderer::new(Backend::Hardware)?);
        *slot = Some(Rc::clone(&r));
        Ok(r)
    })
}

/// A file and a paste both keep artwork transparency. Only the paste starts
/// without another copy the user can go back to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorSource {
    /// A capture, including one opened from a pin.
    Capture,
    /// A picture opened from a file or an artwork pin.
    Artwork,
    /// Pixels pasted into a new window.
    Paste,
}

/// How an editor window opens.
#[derive(Debug, Clone)]
pub struct EditorOptions {
    /// The last look only. Every picture starts with its frame off.
    pub frame_style: snip_settings::frame::Style,
    /// Show the window. Off for tests that drive it with messages and never show it; such
    /// a window also never takes the mouse capture.
    pub show: bool,
    /// Where the picture came from.
    pub source: EditorSource,
    /// `auto_copy_edits`: each finished edit goes to the clipboard.
    pub auto_copy: bool,
    /// The area to open near (the corner card's): the window is centred on its monitor's
    /// work area. `None`: the primary monitor.
    pub near: Option<Rect>,
    /// The tools' colours and widths to start with; `None`: the defaults.
    pub style: Option<Style>,
    /// Windows' "Animation effects" as the window takes it; `None`: as Windows has it.
    pub animations: Option<bool>,
    /// Acrylic flyouts as the window takes it; `None`: as Windows allows it
    /// ([`snip_win::acrylic_allowed`]: "Transparency effects" on, energy saver off).
    pub acrylic: Option<bool>,
    /// The tool memory Core shares with the overlay: the editor starts with the tool it
    /// gives and remembers the tools chosen in it. `None`: its own, which
    /// starts on Select.
    pub tools: Option<ToolMemory>,
    /// `[text] enabled`: text recognition may run in this window. Off by default, so a
    /// window opened without the settings never starts it.
    pub text: bool,
    /// `[text] pen_hides_words`: solid lines over a word hide it in a copy. On by default,
    /// as the setting.
    pub pen_hides: bool,
    /// The renderer to paint with: Core's, which the overlay shares, so no window makes a
    /// graphics device of its own. `None`: one the editors opened without it share.
    pub renderer: Option<Rc<Renderer>>,
    /// The colour picker's "Copy on click" (`picker_copy_on_click`): a pick copies its
    /// value at once. Off by default, so a window opened without the settings never
    /// touches the clipboard by itself.
    pub picker_copy_on_click: bool,
    /// The format "Copy on click" copies in (`picker_copy_format`).
    pub picker_copy_format: PickerCopyFormat,
    /// Pin to screen (`[screenshots] pins`): the "..." menu's "Pin to screen" and Ctrl+T.
    /// On by default, as the setting.
    pub pins: bool,
}

impl Default for EditorOptions {
    fn default() -> EditorOptions {
        EditorOptions {
            frame_style: Default::default(),
            show: true,
            source: EditorSource::Capture,
            auto_copy: true,
            near: None,
            style: None,
            animations: None,
            acrylic: None,
            tools: None,
            text: false,
            pen_hides: true,
            renderer: None,
            picker_copy_on_click: false,
            picker_copy_format: PickerCopyFormat::Last,
            pins: true,
        }
    }
}

/// What an editor window's "Pin to screen" pins ([`Editor::pin_source`]).
pub struct PinSource {
    /// Prepared output for Frame or Spotlight. The image and drawing below
    /// remain in source coordinates and must not be used to publish this pin.
    pub(crate) framed: Option<SaveInput>,
    /// Transparent pixels are artwork, not a capture mask.
    pub opened_picture: bool,
    /// The picture, on Core's graphics device.
    pub image: Image,
    /// The same picture in memory, for reading the pinned picture back.
    pub picture: Arc<Bitmap>,
    /// Its drawing, without the editor's undo history.
    pub drawing: snip_draw::Document,
    /// The part pinned, in picture pixels: the crop, else the whole picture.
    pub part: Rect,
    /// Where that part shows on the screen now, physical pixels.
    pub shown: Rect,
}

/// Only a complete, unedited output may stand in for the original capture.
pub(crate) fn uses_original_pixels(doc: &snip_draw::Document) -> bool {
    doc.frame().is_none() && doc.picture_change() == snip_draw::PictureChange::Original
}

/// HEX and RGB show the colour at full opacity, even on translucent artwork.
fn picker_colour(pixel: [u8; 4]) -> [u8; 4] {
    let [b, g, r, _] = snip_output::encode::unpremultiply(pixel);
    [b, g, r, 255]
}

/// What an editor window asks Core to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditorRequest {
    /// Remember a look without enabling it on the next picture.
    FrameStyle(snip_settings::frame::Style),
    /// A new attempt invalidates a delayed dismissal of an older failure.
    CaptureSaving(u64),
    /// Save succeeded or the user chose Don't save. Only an unchanged
    /// original supplies a file that can stand in for a pending write.
    CaptureResolved(u64, Instant, Option<PathBuf>),
    /// Pin the picture as it is now to the screen ("Pin to screen" in More, Ctrl+T); the
    /// window stays open. Core reads it with [`Editor::pin_source`].
    Pin,
    /// Share the current, flattened picture after window dispatch.
    Share,
    /// A worker reply or cancellation needs the editor owner.
    PollShare,
    /// Open the screenshots folder ("Open screenshots folder" in More).
    OpenFolder,
    /// Open Facet's Settings ("Settings" in More).
    OpenSettings,
    /// The colour picker's "Copy on click" switch was turned to this: remember it.
    PickerCopyOnClick(bool),
}

/// What the colour picker's painted pixels were made from (`State::painted`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PaintedKey {
    revision: u64,
    crop: Option<Rect>,
}

/// A save or copy worker may still be encoding these pixels. Only reuse them
/// for the exact document revision, including its crop. Never keep a picture
/// alive just in case another request follows.
#[derive(Default)]
struct SharedOutput {
    revision: u64,
    pixels: Weak<Bitmap>,
    rows: Weak<snip_output::save::EditedPicture>,
    building: row_copy::Building,
}

/// An immutable snapshot of the edit at the time of a save or copy.
#[derive(Clone)]
pub(crate) enum SaveInput {
    Framed(Arc<frame::Output>),
    Ready(Arc<Bitmap>),
    Rows(Arc<snip_output::save::EditedPicture>),
}

impl SaveInput {
    /// Resolve exactly the revision requested. Share and file consumers
    /// should call this on their worker, after taking the snapshot on the UI.
    pub(crate) fn bitmap(&self) -> Option<Arc<Bitmap>> {
        match self {
            Self::Ready(b) => Some(b.clone()),
            Self::Rows(rows) => rows.bitmap().map(Arc::new),
            Self::Framed(output) => output.pixels(),
        }
    }
}

impl SharedOutput {
    fn remember(&mut self, revision: u64, pixels: &Arc<Bitmap>) {
        self.revision = revision;
        self.building = row_copy::Building::default();
        self.pixels = Arc::downgrade(pixels);
        self.rows = Weak::new();
    }

    fn remember_rows(&mut self, revision: u64, rows: &Arc<snip_output::save::EditedPicture>) {
        self.revision = revision;
        self.building = row_copy::Building::default();
        self.pixels = Weak::new();
        self.rows = Arc::downgrade(rows);
    }

    fn for_save(&self, revision: u64) -> Option<SaveInput> {
        if self.revision != revision {
            return None;
        }
        self.pixels
            .upgrade()
            .or_else(|| self.building.ready())
            .map(SaveInput::Ready)
            .or_else(|| self.rows.upgrade().map(SaveInput::Rows))
    }

    fn get(&mut self, revision: u64) -> Option<Arc<Bitmap>> {
        match self.for_save(revision)? {
            SaveInput::Framed(output) => output.pixels(),
            SaveInput::Ready(pixels) => Some(pixels),
            SaveInput::Rows(rows) => {
                let pixels = Arc::new(rows.bitmap()?);
                self.pixels = Arc::downgrade(&pixels);
                Some(pixels)
            }
        }
    }

    /// Use a read-back that already belongs to this edit. A different edit
    /// leaves the pending copy untouched.
    fn finish_read_back(
        &mut self,
        drawing: u64,
        (revision, work): &mut (u64, Flattening),
    ) -> Result<Option<Arc<Bitmap>>, WinError> {
        if *revision != drawing {
            return Ok(None);
        }
        if let Some(pixels) = self.get(drawing) {
            return Ok(Some(pixels));
        }
        let b = work.wait()?.ok_or(WinError::new(
            "editor: missing read-back",
            windows::Win32::Foundation::E_FAIL.0,
        ))?;
        let pixels = Arc::new(b);
        self.remember(drawing, &pixels);
        Ok(Some(pixels))
    }
}

/// Keep the output kind with its revision, even if the user toggles Frame
/// or undoes an edit before the writer answers.
#[derive(Clone, Copy)]
struct SaveRevision {
    drawing: u64,
    original: bool,
    framed: bool,
}

/// The workers leave copy, recognition and save results here for the
/// editor to read at its next message.
#[derive(Default)]
struct Answers {
    /// Set by worker threads before posting `WM_EDITOR_WAKE`, avoiding mutex locks on
    /// every Win32 message (1-8 kHz `WM_MOUSEMOVE` / `WM_SETCURSOR`) when idle.
    pending: AtomicBool,
    /// The ticket of a manual copy (None for automatic) and its result.
    list: Mutex<Vec<(Option<ClipTicket>, CopyEnd)>>,
    /// The recognitions finished and not yet read ([`State::text_sink`]).
    texts: Mutex<Vec<Done>>,
    /// A reply can be read after Core learns of an automatic save failure.
    saves: Mutex<Vec<(SaveRevision, SaveOutcome, Instant)>>,
}

impl Answers {
    fn wake(&self, hwnd: isize) {
        self.pending.store(true, Ordering::Release);
        // SAFETY: posting to a window handle is safe from any thread; a window gone
        // meanwhile only makes the call fail.
        let _ = unsafe {
            PostMessageW(
                Some(HWND(hwnd as *mut core::ffi::c_void)),
                WM_EDITOR_WAKE,
                WPARAM(0),
                LPARAM(0),
            )
        };
    }
}

enum CopyConfirmation {
    Caption,
    Words,
    Code(ControlId),
    Colour { button: ControlId, colour: [u8; 4] },
}

/// Only explicit Save and Copy can wait for fresh painted strips.
enum RowRead {
    Ready,
    Wait,
}

/// Whether a save waits for its file to be written ([`State::save_to`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Saving {
    /// Written before the call returns: a save the close waits on.
    Wait,
    /// Encoded and written on a thread of its own; the answer comes later.
    Background,
}

/// Scan text's highlights as [`Shown`] tells them apart.
#[derive(Debug, Clone, Copy, PartialEq)]
struct WordsShown {
    /// [`ScanState::revision`].
    revision: u64,
    /// The words, by [`WordLines::id`].
    lines: u64,
    /// Where the read part's top-left lies, in picture pixels.
    origin: Point,
    selected: Option<(WordIndex, WordIndex)>,
    hovered: Option<WordIndex>,
}

/// Where a drag of the crop rectangle started.
#[derive(Debug, Clone, Copy)]
struct CropDrag {
    handle: Handle,
    from: PointF,
    original: Rect,
}

/// What shows besides the picture and its drawing, compared between frames to find what
/// to repaint: each part by a hash of all it shows and where it paints, so a message costs
/// no copy of the toolbar, the flyout, the tooltip or the magnifier's pixels.
#[derive(Clone, Copy, PartialEq)]
struct Shown {
    bar: Option<Print>,
    /// With a hash of its kind and place: a flyout of another kind, or one moved, opens.
    flyout: Option<(Print, u64)>,
    pinned_format: Option<Print>,
    tooltip: Option<Print>,
    /// The zoom chip.
    zoom_chip: Option<Print>,
    magnifier: Option<Print>,
    crop: Option<Rect>,
    /// The toast under the command row.
    toast: Option<Print>,
    /// Scan text's highlights, while they show.
    words: Option<WordsShown>,
    /// Scan text's QR chips with the button hovered, and where they paint.
    chips: Option<Print>,
    /// The colour picker's bar (with its menu, while open, and the focus), and whether its
    /// menu is open.
    picker: Option<(Print, bool)>,
}

/// The colour picker's bar while the picker is the tool: the overlay's own bar
/// ([`editor_picker_bar`]), under the command row.
struct PickerBar {
    bar: Bar,
    /// The button with the keyboard focus (Tab).
    focus: Option<ControlId>,
    /// The tool chosen before the picker, which Back (and Esc) returns to.
    back: Tool,
    /// The main button went down on the bar: it acts on release ([`Bar::click`]), over the
    /// button it went down on.
    pressed: bool,
    pressed_on: Option<ControlId>,
    /// Its buttons' blends and its menu's reveal, as on the overlay.
    motion: BarAnimations,
}

/// A message's toast while it shows ([`State::show_toast`]).
struct ShownToast {
    /// When it appeared.
    since: Instant,
    kind: ToastKind,
    /// What it says ([`message_text`]).
    text: Cow<'static, str>,
    /// Its text measured, and the scale it was measured at.
    measured: (ToastText, u32),
    /// When a flyout or a menu opened and took its place: it fades out from then.
    dismissed: Option<Instant>,
}

/// A part of [`Shown`]: a hash of what it shows, and where it paints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Print {
    hash: u64,
    rect: Rect,
}

fn print_of(what: &impl std::hash::Hash, rect: Rect) -> Print {
    use std::hash::Hasher;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    what.hash(&mut h);
    Print {
        hash: h.finish(),
        rect,
    }
}

/// What kept an editor open since Core last began to ask about unsaved changes: that ends its
/// round of questions, whatever the drawings say by then.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Kept {
    /// A question was answered with Cancel, or its Save led to no file.
    pub(crate) cancelled: bool,
    pub(crate) save_failed: bool,
}

thread_local! {
    /// Of all editors: they live on Core's thread.
    pub(crate) static KEPT: Cell<Kept> = const { Cell::new(Kept { cancelled: false, save_failed: false }) };
}

fn note_kept(note: impl FnOnce(&mut Kept)) {
    let mut kept = KEPT.get();
    note(&mut kept);
    KEPT.set(kept);
}

struct State {
    automation: Option<Box<crate::uia::Uia>>,
    share_watch: Option<sharing::Watch>,
    #[cfg(test)]
    share_receiver: Option<sharing::StandIn>,
    framing: Option<Box<frame::Active>>,
    frame_style: snip_settings::frame::Style,
    capture_area: Option<Rect>,
    captured_parts: crate::overlay_window::Retained,
    spot: Option<Box<spotlight::Active>>,
    // Shared by Spotlight and the masked source for scaled previews.
    picture_layer: RefCell<Option<Box<snip_render::SpotlightLayer>>>,
    hwnd: HWND,
    /// Shared with the other editors and, from Core, the overlay.
    renderer: Rc<Renderer>,
    /// The renderer's [`Renderer::generation`] the swap chain and the picture were made
    /// at: another one means they are on a lost device ([`State::recover`]).
    built_on: u64,
    /// When to retry a failed swap chain or picture, and on which generation it failed.
    recover_after: Option<(Instant, u64)>,
    target: Option<Target>,
    image: Option<Image>,
    picture: Arc<Bitmap>,
    file: Option<PathBuf>,
    /// Name only, from an imported file or pin. Never a replacement target.
    imported_name: Option<Arc<str>>,
    /// Whether `file` was written with Frame on.
    file_framed: bool,
    source: EditorSource,
    capture: Option<u64>,
    markup: Markup,
    /// The client area as one "monitor", which flyouts and tooltips stay inside.
    layout: Layout,
    scale: u32,
    dark: bool,
    accent: [u8; 4],
    mica: bool,
    client: Size,
    zoom: Zoom,
    /// Where the visible picture's top-left is in the window.
    pan: PointF,
    /// The zoom follows the window's size (fit) until the user zooms.
    fitted: bool,
    wheel_rest: i32,
    /// The crop tool is on, with this rectangle in picture pixels.
    crop: Option<Rect>,
    crop_drag: Option<CropDrag>,
    /// The crop tool's marks and dim coming in and going ([`CropMotion`]).
    crop_motion: CropMotion,
    /// The crop rectangle when the crop tool went (picture pixels): its marks and dim fade
    /// out there while [`State::crop_motion`] runs.
    crop_gone: Option<Rect>,
    /// A middle-button pan: where it started and the pan then.
    pan_drag: Option<(Point, PointF)>,
    /// A mouse press is under way (the capture is ours when the window shows).
    pressing: bool,
    /// The compositor's clock boosted while a press drags ([`snip_render::ClockBoost`]).
    press_boost: Option<snip_render::ClockBoost>,
    /// Cancels any queued or retrying helper-thread foreground switch when the editor closes.
    foreground_gate: ForegroundGate,
    /// Monotonic counter tagging each helper foreground request for this window.
    foreground_gen: usize,
    /// Active off-thread foreground acquisition when opened over a full-screen game.
    foreground_pending: Option<EditorForegroundPending>,
    /// Recycled Take reply slot reused across editor foreground requests.
    reusable_reply: Option<ForegroundReplySlot>,
    /// Platform foreground/visibility/clip hooks (replaced in unit tests).
    fg_hooks: EditorForegroundHooks,
    /// The compositor's clock boosted while a VRR/DRR animation runs without a held press.
    anim_boost: Option<snip_render::ClockBoost>,
    /// We are letting go of the capture ourselves: its WM_CAPTURECHANGED is no loss.
    releasing: bool,
    /// The colour picker's colour, `[b, g, r, a]`; alpha 0 before the first pick since it
    /// became the tool.
    picked: [u8; 4],
    /// The colour picker's bar, while it is the tool.
    picker: Option<PickerBar>,
    /// The command row's button with the keyboard focus (Tab, the arrows);
    /// `None` while the focus is on the picture. A mouse press hides it.
    row_focus: Option<ControlId>,
    /// The open flyout's control with the keyboard focus: its first one when the keyboard
    /// opened it, then where the arrows take it.
    flyout_focus: Option<ControlId>,
    /// The format the picker's bar shows the colour in, as last chosen in this window.
    picker_format: ColorFormat,
    /// The colour picker's "Copy on click", and the format it copies in.
    picker_copy_on_click: bool,
    picker_copy_format: PickerCopyFormat,
    /// Pin to screen (`[screenshots] pins`): "Pin to screen" and Ctrl+T.
    pins: bool,
    /// The format last copied by hand from the picker's bar (HEX until then).
    picker_last_copied: ColorFormat,
    /// The picker's bar's acrylic and shadows, kept apart from the flyouts' and the toast's
    /// (each reads its own picture of what is under it).
    picker_backdrop: snip_render::Backdrop,
    /// What the window shows under the picker's bar and its menu (and round them, by the
    /// blur's reach), for its acrylic: made when it appears, and again only when the canvas
    /// changes there.
    picker_scene: Option<FlyoutScene>,
    /// What the picker's bar's first frame needs was made ahead, as the pointer came to its
    /// button ([`State::prepare_picker`]), for what this key describes.
    picker_ready: Option<u64>,
    /// When the picker opened, until its bar's first frame (logged with what it cost).
    picker_opened: Option<(Instant, bool)>,
    /// What the picker's bar's first frame cost to paint and present, and whether what it
    /// needs was made ahead, for the tests.
    #[cfg(test)]
    picker_first_frame: Option<(std::time::Duration, bool)>,
    magnifier: Option<(Magnifier, Bitmap)>,
    magnifier_fade: crate::picker::MagnifierFade,
    /// What the colour picker reads while it is the tool: the picture as painted (with its
    /// drawing, blurs applied, cut to the crop) and that bitmap's top-left in picture
    /// pixels, made once per drawing revision and crop.
    painted: Option<(PaintedKey, Arc<Bitmap>, Point)>,
    tooltip: Option<Tooltip>,
    /// How far the picture is zoomed, in the tooltip's look over the canvas's bottom
    /// ([`State::show_zoom_chip`]), while the zoom changes and [`ZOOM_CHIP_HOLD`] after.
    zoom_chip: Option<Tooltip>,
    zoom_chip_until: Instant,
    /// What [`State::zoom_chip`] was made for: the percentage, the canvas and the scale. A
    /// zoom step that changes none of them (a slider drag between two percentages) leaves
    /// the chip and its hold alone.
    zoom_chip_key: Option<(u32, Rect, u32)>,
    /// The button the pointer rests on, waiting for the tooltip's time.
    resting: Option<TipTarget>,
    /// Earliest an armed timer may show the current button's tip.
    tooltip_after: Option<Instant>,
    /// The toolbar (or chip) a tooltip showed on, while the pointer stays over it: another
    /// button's there shows at once, without the hover time, as WinUI's do.
    tip_warm: Option<Rect>,
    /// Cached Windows mouse hover delay (`SPI_GETMOUSEHOVERTIME`), refreshed on
    /// `WM_SETTINGCHANGE` so hovering buttons does not invoke `SystemParametersInfoW`.
    hover_time_ms: u32,
    /// The contrast theme's generation this window last painted with
    /// ([`snip_render::contrast::heard`]).
    contrast_seen: u32,
    tracking_leave: bool,
    last: Option<Shown>,
    /// Window pixels to paint at the next frame; `whole` paints everything.
    parts: Vec<Rect>,
    /// `parts` merged for the frame being painted ([`merge_into`]), kept so a frame
    /// allocates no list of its own.
    merged: Vec<Rect>,
    whole: bool,
    /// A frame waits for the display.
    deferred: bool,
    /// Adaptive VRR detector and input-after-gap immediate-present gate (passive on fixed-rate
    /// desktops).
    pacer: VrrPacer,
    /// When true, the next `paint_now()` call submits with `SyncInterval = 0` (`present_immediate`
    /// / `present_parts_immediate`). Only set for input-driven changed frames after a gap under VRR.
    present_immediate_next: bool,
    /// Tracks whether the previous `paint_now()` left an animation deferred, so settling
    /// captures one idle compositor snapshot when VRR is active.
    was_animating: bool,
    /// True after at least one `SyncInterval = 0` present on this swap chain so subsequent
    /// `frame_waitable` signal wakes drain any stacked retirement credits before painting.
    /// Always `false` on fixed-rate desktops (zero extra syscalls).
    waitable_stale: bool,
    #[cfg(test)]
    stretch_samples: std::collections::VecDeque<(
        Option<snip_render::SwapSample>,
        Option<compositor_stats::DetailedCounts>,
    )>,
    #[cfg(test)]
    recheck_samples: std::collections::VecDeque<Option<compositor_stats::DetailedCounts>>,
    /// The time the VRR pacer reads instead of the real clock, when a test sets it
    /// ([`State::pacer_now`]).
    #[cfg(test)]
    pacer_clock: Option<Instant>,
    /// The time a frame's motion is worked out at instead of the real clock, when a test
    /// sets it ([`State::frame_now`]).
    #[cfg(test)]
    frame_clock: Option<Instant>,
    /// The frame being made: the one time all of it is worked out at ([`State::frame_now`]).
    frame_time: Option<Instant>,
    /// `collect_changes()` was deferred during a `driven()` drag so 1-8 kHz input does not
    /// re-hash `shown_now()` until the swap chain's next frame signal.
    schedule_pending: bool,
    /// A frame took the display's signal (its wait, or [`Target::frame_ready`]) and found
    /// nothing to present (a crop handle or a pan pressed, a move that changed nothing). No
    /// other signal comes before a present, so the next change paints at once.
    frame_in_hand: bool,
    /// The message being handled is the wheel's ([`State::driven`]).
    wheeled: bool,
    /// A burst of wheel messages (zoom or scroll) goes on: the picture is drawn with
    /// linear interpolation until it settles ([`WHEEL_TIMER`]).
    wheeling: bool,
    wheel_until: Instant,
    /// Some ink on the canvas is drawn as made for another zoom
    /// ([`snip_render::Target::limit_ink`]): frames follow until none is.
    ink_stands_in: bool,
    /// The zoom the last frame showed.
    painted_zoom: f32,
    /// While the pen or the highlighter draws on a shown window: the pointer's path taken
    /// so far, so a fast stroke gets every position, not only the move messages'.
    ink: Option<InkTrail>,
    auto: AutoCopy,
    auto_copy: bool,
    /// When the step the automatic copy shows was made: what was copied since stays.
    auto_ticket: ClipTicket,
    /// Only this manual copy can still show its success message.
    picture_notice: Option<(ClipTicket, &'static str)>,
    /// The automatic copy's picture on its way back from the graphics card, taken without
    /// waiting at a later message or [`COPY_TIMER`] ([`State::poll_copy`]).
    copy_back: Option<(u64, Flattening)>,
    shared_output: SharedOutput,
    row_copies: row_copy::Copies,
    /// An automatic copy is held until [`AUTO_COPY_TIMER`] fires ([`State::auto_copy_soon`]).
    copy_due: bool,
    copy_after: Instant,
    /// Keep the saved snapshot for an automatic copy of this revision,
    /// even if the device is lost before the hold ends.
    saved_copy: Option<(u64, SaveInput)>,
    /// How long it is held: [`AUTO_COPY_HOLD`]; zero copies at once (tests).
    copy_hold: Duration,
    answers: Arc<Answers>,
    /// Text recognition; its results come back through `answers`.
    text: TextActions,
    /// Scan text's words and chips on this picture.
    scan: Scan,
    copy_text: CopyText,
    /// The confirmation can expire before the copy answers. Success still
    /// supersedes an older picture held at the click.
    copying_text: Option<PendingText<ClipTicket>>,
    text_feedback: Option<CopyConfirmation>,
    /// Hands a QR code's address to Windows (Open link, Send email, Call phone number);
    /// `false` when it could not. Tests replace it: nothing ever opens.
    open_address: fn(&str) -> bool,
    /// Copies the flattened picture (Ctrl+C, Copy, the automatic copy).
    copy_image: CopyImage,
    png_copies: Option<Rc<crate::app::PngCopies>>,
    requests: Vec<EditorRequest>,
    show: bool,
    closed: bool,
    opened: Instant,
    first_frame: Option<Duration>,
    /// The newest background save's thread, which first waits for the one before it.
    save_running: Option<std::thread::JoinHandle<()>>,
    /// The newest request and its snapshot. None if it failed before queuing,
    /// even while older writers still have answers to send.
    saving_to: Option<(Replacement, SaveRevision)>,
    /// The background saves whose answer is not read yet.
    saves_out: usize,
    /// WM_CLOSE can drain a failed answer just before it asks whether to close.
    failed_save: bool,
    /// The user closed the window while a save of its drawing as it is still ran: it is
    /// hidden, and closes once the file is written ([`State::finish_closing`]).
    closing: bool,
    /// Where the open's time went, for its log line: since `opened`, the window made, its
    /// target made, the picture on the device, the first frame painted (ms).
    open_steps: [f64; 4],
    /// For tests: the next paints that find the device lost as they start, and how many
    /// paints were tried.
    #[cfg(test)]
    lose_paints: (u32, u32),
    /// For tests: the next paint fails with the device still there.
    #[cfg(test)]
    fail_paint: bool,
    /// For tests: making the flattened picture fails, as a graphics error makes it.
    #[cfg(test)]
    fail_flatten: bool,
    #[cfg(test)]
    fail_timer: Option<usize>,
    #[cfg(test)]
    test_picker_cancelled: Option<bool>,
    #[cfg(test)]
    test_save_path: Option<PathBuf>,
    /// For tests: a picture on its way back from the graphics card is not ready yet.
    #[cfg(test)]
    hold_read_back: bool,
    /// For tests: a background save waits for this before it encodes.
    #[cfg(test)]
    save_gate: Option<std::sync::mpsc::Receiver<()>>,
    /// For tests: release a held save just as this editor starts waiting for it.
    #[cfg(test)]
    release_at_join: Option<std::sync::mpsc::Sender<()>>,
    /// For tests: what [`State::schedule`] last found changed (`None`: everything).
    #[cfg(test)]
    scheduled: Option<Vec<Rect>>,
    /// For tests: the window rectangles the last frame painted and presented (`None`:
    /// everything).
    #[cfg(test)]
    presented: Option<Vec<Rect>>,
    /// For tests that measure: each frame's paint and present time, in ms.
    #[cfg(test)]
    frame_ms: Vec<(f64, f64)>,
    backdrop: snip_render::Backdrop,
    /// A message's toast under the command row ([`bar_toast`]), as the overlay's beside its
    /// bars, while it shows.
    toast: Option<ShownToast>,
    /// The copy button confirming a copy in place (the picker's value, a QR chip's Copy):
    /// its check instead of a toast.
    copied: CopiedCheck,
    /// The QR chips' copy buttons' cross-fades (the picker's bar has its own, in
    /// [`PickerBar::motion`]).
    chip_copies: CopyFades,
    /// Windows' "Animation effects" when the window opened.
    animations: bool,
    /// The flyout showing, opening, or gone and fading out ([`snip_render::FLYOUT`]).
    flyout_motion: Appearing<snip_render::Flyout>,
    /// The picker's bar's animations once it went, while it fades out and slides up
    /// ([`snip_render::BAR`]); opened again meanwhile, it comes back from there.
    picker_leaving: Option<BarAnimations>,
    /// The command row, which turns into the crop bar and back: the old buttons blend into
    /// the new ([`snip_render::BLEND`]); shown at once with the window.
    row_motion: Appearing<Bar>,
    /// The command row's buttons blending into their hover, press and checked looks.
    row_looks: BarLooks,
    /// The open flyout's rows, swatches and switch knobs blending into their looks.
    flyout_looks: FlyoutLooks,
    /// A zoom from the buttons, their keys or Fit, while it glides ([`ZOOM_GLIDE`]).
    zoom_glide: Option<ZoomGlide>,
    /// Opt-in per-window presentation trace (`SNIP_EDITOR_FRAME_TRACE`), `None` when off.
    trace: Option<EditorTrace>,
    /// Coalesced input events awaiting the next traced frame (used only when `trace` is on).
    trace_input_count: u32,
    trace_first_input_qpc: Option<i64>,
    trace_last_input_qpc: Option<i64>,
    trace_woke_qpc: Option<i64>,
    trace_trigger: EditorTrigger,
    /// The tooltip, fading in and out ([`snip_render::TIP`]).
    tip_motion: Appearing<Tooltip>,
    /// The zoom chip, fading in and out as a tooltip.
    zoom_chip_motion: Appearing<Tooltip>,
    /// Scan text's highlights and its QR chips, fading in and out ([`snip_render::TIP`]).
    words_motion: Appearing<Highlights>,
    chips_motion: snip_render::ChipAnimations,
    /// Flyouts are acrylic, over what the window shows under them.
    acrylic: bool,
    /// The acrylic was fixed by [`EditorOptions::acrylic`]: Windows' changes leave it.
    acrylic_fixed: bool,
    sizing: bool,
    /// What the window shows under the open flyout (and round it, by the blur's reach),
    /// for its acrylic: made when it opens and again when that changes.
    flyout_scene: Option<FlyoutScene>,
    // Keep two small acrylic samples when the menu is far from the strip.
    pinned_scene: Option<FlyoutScene>,
    /// The held-open format bar's blurred backdrop, apart from its menu's: a [`Backdrop`]
    /// keeps one picture's, and both paint in one frame.
    ///
    /// [`Backdrop`]: snip_render::Backdrop
    pinned_backdrop: snip_render::Backdrop,
    /// Where the canvas changed (window pixels) since [`State::refresh_glass`] last looked.
    under: Vec<Rect>,
    /// For tests: how many times a flyout or pinned format backdrop was sampled.
    #[cfg(test)]
    flyout_scenes: Cell<usize>,
    /// The toast's acrylic: its blurred backdrop and its shadow, kept apart from the
    /// flyouts' (a flyout opening while the toast fades out reads another picture).
    toast_backdrop: snip_render::Backdrop,
    /// What the window shows under the toast where it rests (and round it, by the blur's
    /// reach), for its acrylic: made when it appears, and again only when the canvas
    /// changes there ([`State::toast_scene_stale`]).
    toast_scene: Option<FlyoutScene>,
    /// For tests: how many times the toast's backdrop was made.
    #[cfg(test)]
    toast_scenes: usize,
    /// The unsaved-changes question while it asks ([`State::ask_unsaved`]).
    question: Option<unsaved::Question>,
    /// The question showing, opening, or answered and fading out ([`snip_render::DIALOG`]).
    question_motion: Appearing<Bar>,
    /// Its buttons blending into their hover and press looks.
    question_looks: BarLooks,
    /// Its panel's shadow, kept apart from the flyouts'.
    question_backdrop: snip_render::Backdrop,
    /// Scan text's glow round the picture: when the scan started, and when the glow began
    /// to fade out ([`scan_glow`]).
    scan_glow: Option<(Instant, Option<Instant>)>,
}

/// The number of the QR code chip `c` is for.
fn chip_index(c: &Chip) -> usize {
    match c.copy.id {
        ControlId::QrCopy(i) => usize::from(i),
        _ => usize::MAX,
    }
}

/// Scan text on the editor's picture. The words themselves are the
/// window's [`TextActions`]'.
#[derive(Default)]
struct Scan {
    /// The part of the picture read (picture pixels): the crop then, or all of it.
    part: Option<Rect>,
    /// What the overlay's scan keeps too: the part's origin, the words selected, the chip
    /// hovered, a Quick redact waiting.
    shared: ScanState,
    /// The chips of the QR codes found, in window pixels, placed for [`Scan::chips_for`].
    chips: Vec<Chip>,
    /// Retry placement when a notice or zoom badge frees space for the stack.
    chips_overflow: bool,
    /// Reused across pans and zoom steps. Codes first, then the words.
    obstacles: Vec<Rect>,
    /// The codes that have a chip (none under a hiding object), in window pixels, in the
    /// chips' order.
    shown_codes: Vec<Rect>,
    /// The view the chips were placed for ([`State::chips_key`]).
    chips_for: Option<u64>,
    /// The chip button the main button went down on; it acts on release over it.
    chip_press: Option<ControlId>,
}

/// Hands the requested snapshot and its original ticket to the clipboard owner.
/// Tests replace [`copy_image_now`] to check the handoff without a clipboard.
type CopyImage = fn(SaveInput, ClipTicket, crate::app::CopyDone);

/// The canvas under an open flyout, painted off-screen once, for the flyout's acrylic.
struct FlyoutScene {
    target: Target,
    /// Where its top-left pixel is in the window.
    origin: Point,
    /// What it shows ([`State::canvas_key`]).
    key: u64,
    /// How many of [`State::under`]'s changes it shows already.
    seen: usize,
}

impl FlyoutScene {
    /// Where it lies in the window.
    fn area(&self) -> Rect {
        let size = self.target.size();
        Rect {
            left: self.origin.x,
            top: self.origin.y,
            right: self.origin.x + size.w as i32,
            bottom: self.origin.y + size.h as i32,
        }
    }
}

/// An editor window on one picture. Dropping it closes the window (unsaved changes are
/// dropped: Core asks before that, see [`Editor::needs_save_on_exit`]).
pub struct Editor {
    state: Box<RefCell<State>>,
    share: Option<Box<(u64, snip_win::share::Job)>>,
}

fn win(context: &'static str) -> impl Fn(windows::core::Error) -> WinError {
    move |e| WinError::new(context, e.code().0)
}

fn grow(r: Rect, by: i32) -> Rect {
    Rect {
        left: r.left - by,
        top: r.top - by,
        right: r.right + by,
        bottom: r.bottom + by,
    }
}

/// What a QR chip's fade layer has to hold: its panel and the panel's shadow, which paints
/// up to 33 DIP past it at any scale; `reach` is [`SHADOW_REACH_DIP`] in pixels, as the
/// chips' repainted areas have it. A layer left unbounded is made as large as the canvas.
fn chip_layer(c: &Chip, reach: i32) -> RectF {
    RectF::from(grow(c.rect, reach))
}

fn single_layout(client: Size, scale: u32) -> Result<Layout, WinError> {
    Layout::new(vec![Monitor {
        id: MonitorId(0),
        bounds: Rect {
            left: 0,
            top: 0,
            right: client.w.max(1) as i32,
            bottom: client.h.max(1) as i32,
        },
        scale_percent: scale,
        hdr: false,
    }])
    .map_err(|_| WinError::new("editor: layout", windows::Win32::Foundation::E_FAIL.0))
}

fn picture_blocks_update(open: bool, has_file: bool, modified: bool) -> bool {
    open && (!has_file || modified)
}

#[test]
fn update_waits_for_a_file_even_before_the_first_edit() {
    assert!(picture_blocks_update(true, false, false));
    assert!(picture_blocks_update(true, true, true));
    assert!(!picture_blocks_update(true, true, false));
    assert!(!picture_blocks_update(false, false, false));
}

impl Editor {
    #[cfg(test)]
    pub(crate) fn remove_mark_for_tests(&self, undo: bool) {
        let doc = &mut self.state.borrow_mut().markup.doc;
        assert!(if undo { doc.undo() } else { doc.clear() });
        assert!(uses_original_pixels(doc));
    }

    #[cfg(test)]
    pub(crate) fn copy_file_for_tests(&self) {
        let s = self.state.borrow();
        let ticket = ClipTicket::at_sequence(0);
        s.png_copies.as_ref().unwrap().copy(
            Arc::clone(&s.picture),
            ticket,
            s.copy_reply(Some(ticket)),
        );
    }

    #[cfg(test)]
    pub(crate) fn start_crop_for_tests(&self) {
        self.state.borrow_mut().start_crop();
    }

    pub(crate) fn set_imported_name(&self, name: Option<Arc<str>>) {
        self.state.borrow_mut().imported_name = name;
    }

    pub(crate) fn transfer_name(&self) -> Option<Arc<str>> {
        self.state.try_borrow().ok()?.transfer_name()
    }

    pub(crate) fn set_png_copies(&self, copies: Rc<crate::app::PngCopies>) {
        self.state.borrow_mut().png_copies = Some(copies);
    }

    pub(crate) fn blocks_update(&self) -> bool {
        let Ok(s) = self.state.try_borrow() else {
            return true;
        };
        picture_blocks_update(
            !s.closed,
            s.file.is_some(),
            s.is_modified()
                || s.markup.editing_label()
                || s.markup.pressed()
                || s.markup.tools.in_progress().is_some()
                || s.crop.is_some(),
        )
    }

    /// Makes the renderer the editor windows opened without one share
    /// ([`EditorOptions::renderer`]) ahead of the first one, so opening one does not wait
    /// for a graphics device. Not needed with Core's renderer.
    pub fn prepare() -> Result<(), WinError> {
        own_renderer().map(drop)
    }

    /// Opens an editor window on `picture` (the corner card's, shared, not copied), with
    /// `file` the file it was saved to, if any, and the default options.
    pub fn open(picture: Arc<Bitmap>, file: Option<PathBuf>) -> Result<Editor, WinError> {
        Editor::open_with(picture, file, EditorOptions::default())
    }

    /// [`Editor::open`] with `options`.
    pub fn open_with(
        picture: Arc<Bitmap>,
        file: Option<PathBuf>,
        options: EditorOptions,
    ) -> Result<Editor, WinError> {
        Editor::open_while(picture, file, options, &|| true)
    }

    pub(crate) fn open_while(
        picture: Arc<Bitmap>,
        file: Option<PathBuf>,
        options: EditorOptions,
        still_waiting: &dyn Fn() -> bool,
    ) -> Result<Editor, WinError> {
        Editor::open_with_hooks(
            picture,
            file,
            options,
            EditorForegroundHooks::default(),
            still_waiting,
        )
    }

    fn open_with_hooks(
        picture: Arc<Bitmap>,
        file: Option<PathBuf>,
        options: EditorOptions,
        fg_hooks: EditorForegroundHooks,
        still_waiting: &dyn Fn() -> bool,
    ) -> Result<Editor, WinError> {
        let opened = Instant::now();
        let renderer = match &options.renderer {
            Some(r) => Rc::clone(r),
            None => own_renderer()?,
        };
        // A graphics reset nobody has noticed yet: the new device for every window now.
        renderer.recover_if_lost()?;
        register_frame_class(CLASS, Some(window_proc))?;
        let (work, scale) = match options.near {
            Some(area) => work_area_for(area)?,
            // Opening from a card or notification used to try the primary again
            // if the first lookup failed during a display change.
            None => primary_work_area().or_else(|_| primary_work_area())?,
        };
        let size = window_size(picture.size, work, scale);
        let at = centred(size, work);
        // The size is the window as seen, title bar included; the frame's invisible
        // borders are added round it.
        let title = dip_to_px(32.0, scale);
        let client = Rect {
            left: at.left,
            top: at.top + title,
            right: at.right,
            bottom: at.bottom,
        };
        // A tall picture opens with its top showing ([`State::open_at_width`]): the first of
        // its tiles is made while the window and its swap chain are.
        let generation = renderer.generation();
        let early = if picture.size.h > 16_384
            && Zoom::fit_width(
                picture.size,
                fit_viewport(
                    canvas_area(client.size(), dip_to_px(COMMAND_ROW_DIP, scale)),
                    scale,
                ),
            )
            .is_some()
        {
            let image = renderer.image_of(&picture)?;
            image.prepare_row(0);
            Some(image)
        } else {
            None
        };
        let outer = frame_outer_for(client, scale * 96 / 100);
        let name = HSTRING::from(window_title(file.as_deref()));
        // SAFETY: the class is registered; the strings live through the call. The window
        // is destroyed by `Editor`'s drop or by its own close.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOREDIRECTIONBITMAP | WS_EX_APPWINDOW,
                CLASS,
                &name,
                WS_OVERLAPPEDWINDOW,
                outer.left,
                outer.top,
                outer.right - outer.left,
                outer.bottom - outer.top,
                None,
                None,
                None,
                None,
            )
        }
        .map_err(win("editor: CreateWindowExW"))?;
        // Not one on a device that another window's message replaced meanwhile.
        let early = early.filter(|_| generation == renderer.generation());
        let made = Editor::finish_open(
            hwnd,
            renderer,
            (picture, early),
            file,
            &options,
            opened,
            fg_hooks,
        );
        let editor = match made {
            Ok(e) => e,
            Err(e) => {
                // SAFETY: our window, made above, with no state pointer yet.
                let _ = unsafe { DestroyWindow(hwnd) };
                return Err(e);
            }
        };
        let mut show_ms = None;
        if options.show {
            if let Err(e) = snip_win::taskbar::identify(hwnd.0 as isize) {
                warn!("editor: cannot group taskbar button: {e}");
            }
            let show_started = Instant::now();
            // Full-screen verdict and verified HWND travel together (`Option<isize>`) and
            // are validated through the shared `decide_editor_foreground` guard so a switch
            // away from a game (or an earlier null read) can never target another app.
            let fs_before = (fg_hooks.full_screen_app)();
            // Device recovery and setup can outlive an open request. Dropping
            // the still-hidden editor destroys its window without taking focus.
            if !still_waiting() {
                return Err(WinError::new(
                    "editor: caller left",
                    windows::Win32::Foundation::E_ABORT.0,
                ));
            }
            (fg_hooks.show_window)(hwnd, SW_SHOWNORMAL);
            let after_fg = (fg_hooks.foreground)();
            match decide_editor_foreground(
                hwnd.0 as isize,
                fs_before,
                after_fg,
                fg_hooks.full_screen_app,
                fg_hooks.foreground,
            ) {
                EditorForegroundDecision::Skip => {
                    info!(
                        "editor: foreground switched away from full-screen game during show; skipping takeover"
                    );
                }
                EditorForegroundDecision::AlreadyInFront { over_game } => {
                    if over_game && (fg_hooks.foreground)() == hwnd.0 as isize {
                        (fg_hooks.free_clip)();
                    }
                    let before = (fg_hooks.describe_window)(after_fg);
                    info!(before, "editor: in front");
                }
                EditorForegroundDecision::HelperThread { game_hwnd } => {
                    let before = (fg_hooks.describe_window)(game_hwnd);
                    let queued = editor
                        .state
                        .borrow_mut()
                        .queue_foreground_on_helper(game_hwnd, before.clone());
                    if queued {
                        info!(before, "editor: foreground queued on helper");
                    } else {
                        warn!(
                            before,
                            "editor: could not queue foreground switch on helper"
                        );
                    }
                }
                EditorForegroundDecision::Sync => {
                    // Showing alone leaves it behind the program in front whenever Windows refuses
                    // the activation (a notification clicked from the notification centre, the
                    // right to the foreground spent by another window): the foreground is asked
                    // for as the overlay and pins do, and a window the show left behind is raised
                    // to the top in the same call, so its entrance plays in front. Nothing brings
                    // it up later.
                    let shown = (fg_hooks.bring_shown)(hwnd.0 as isize);
                    let (front, before) = (shown.front, shown.before);
                    if front.ours {
                        info!(?front, before, "editor: in front");
                    } else {
                        warn!(?front, before, "editor: shown but not in front");
                    }
                    match shown.raise {
                        Some(r) if r.raised && r.covered_after.is_empty() => info!(
                            covered_before = ?r.covered_before,
                            "editor: the show left it behind; raised to the top at once"
                        ),
                        Some(r) => warn!(
                            raised = r.raised,
                            covered_before = ?r.covered_before,
                            covered_after = ?r.covered_after,
                            "editor: the show left it behind and the raise did not put it on top"
                        ),
                        None => {}
                    }
                }
            }
            show_ms = Some(show_started.elapsed().as_secs_f64() * 1000.0);
        }
        let state = editor.state.borrow();
        info!(
            ms = state.first_frame.map(|d| d.as_secs_f64() * 1000.0),
            window_ms = state.open_steps[0],
            target_ms = state.open_steps[1],
            image_ms = state.open_steps[2],
            painted_ms = state.open_steps[3],
            show_ms,
            w = state.picture.size.w,
            h = state.picture.size.h,
            mica = state.mica,
            "editor: opened"
        );
        drop(state);
        Ok(editor)
    }

    fn finish_open(
        hwnd: HWND,
        renderer: Rc<Renderer>,
        (picture, early): (Arc<Bitmap>, Option<Image>),
        file: Option<PathBuf>,
        options: &EditorOptions,
        opened: Instant,
        fg_hooks: EditorForegroundHooks,
    ) -> Result<Editor, WinError> {
        let since = |t: Instant| t.duration_since(opened).as_secs_f64() * 1000.0;
        let window_ms = since(Instant::now());
        let offscreen = cfg!(test) && hwnd == HWND::default();
        let (dark, mica, scale, client, target) = if offscreen {
            let size = Size { w: 1420, h: 800 };
            (true, false, 100, size, renderer.offscreen(size)?)
        } else {
            let dark = snip_win::is_dark_mode();
            let mica = mica_or_solid(hwnd.0 as isize, dark);
            let scale = frame_scale(hwnd.0 as isize);
            let client = frame_client_size(hwnd.0 as isize);
            let target = renderer.for_paced_window(hwnd.0 as isize, true)?;
            (dark, mica, scale, client, target)
        };
        let target_ms = since(Instant::now());
        // A picture taller or wider than one bitmap of the graphics card is held in tiles,
        // each made from `picture` (kept, not copied) as it is needed.
        let image = match early {
            Some(image) => image,
            None => renderer.image_of(&picture)?,
        };
        let image_ms = since(Instant::now());
        let full = Rect {
            left: 0,
            top: 0,
            right: picture.size.w as i32,
            bottom: picture.size.h as i32,
        };
        let style = options.style.unwrap_or_else(default_style);
        let mut markup = Markup::for_editor(full, style, scale, client.w as i32);
        if matches!(options.source, EditorSource::Capture) {
            markup.doc.set_capture_scale(scale);
        }
        markup.start_from(&options.tools.clone().unwrap_or_default());
        markup.set_text_tools(text_tools_for(options.text));
        let mut text = TextActions::new(options.text);
        text.opened_picture = matches!(options.source, EditorSource::Artwork | EditorSource::Paste);
        text.set_pen_hides(options.pen_hides);
        let animations = options
            .animations
            .unwrap_or_else(snip_win::animations_enabled);
        let state = State {
            automation: None,
            share_watch: None,
            #[cfg(test)]
            share_receiver: None,
            framing: None,
            frame_style: options.frame_style,
            capture_area: None,
            captured_parts: None,
            spot: None,
            picture_layer: RefCell::default(),
            hwnd,
            built_on: renderer.generation(),
            recover_after: None,
            renderer,
            target: Some(target),
            image: Some(image),
            picture,
            file,
            file_framed: false,
            imported_name: None,
            source: options.source,
            capture: None,
            markup,
            layout: single_layout(client, scale)?,
            scale,
            dark,
            accent: if offscreen {
                [0; 4]
            } else {
                snip_render::contrast::accent_for_theme(dark)
            },
            mica,
            client,
            zoom: Zoom { factor: 1.0 },
            pan: PointF { x: 0.0, y: 0.0 },
            fitted: true,
            wheel_rest: 0,
            crop: None,
            crop_drag: None,
            crop_motion: CropMotion::new(animations),
            crop_gone: None,
            pan_drag: None,
            pressing: false,
            press_boost: None,
            foreground_gate: ForegroundGate::new(),
            foreground_gen: 0,
            foreground_pending: None,
            reusable_reply: None,
            fg_hooks,
            anim_boost: None,
            releasing: false,
            picked: [0; 4],
            picker: None,
            row_focus: None,
            flyout_focus: None,
            picker_format: ColorFormat::Hex,
            picker_copy_on_click: options.picker_copy_on_click,
            picker_copy_format: options.picker_copy_format,
            pins: options.pins,
            picker_last_copied: ColorFormat::Hex,
            picker_backdrop: snip_render::Backdrop::new(0.0),
            picker_scene: None,
            picker_ready: None,
            picker_opened: None,
            #[cfg(test)]
            picker_first_frame: None,
            magnifier: None,
            magnifier_fade: crate::picker::MagnifierFade::new(animations),
            painted: None,
            tooltip: None,
            zoom_chip: None,
            zoom_chip_until: opened,
            zoom_chip_key: None,
            tip_warm: None,
            hover_time_ms: if offscreen {
                400
            } else {
                snip_win::mouse_hover_time().as_millis() as u32
            },
            contrast_seen: snip_render::contrast::generation(),
            resting: None,
            tooltip_after: None,
            tracking_leave: false,
            last: None,
            parts: Vec::new(),
            merged: Vec::new(),
            whole: true,
            deferred: false,
            pacer: VrrPacer::new(),
            present_immediate_next: false,
            was_animating: false,
            waitable_stale: false,
            #[cfg(test)]
            stretch_samples: std::collections::VecDeque::new(),
            #[cfg(test)]
            recheck_samples: std::collections::VecDeque::new(),
            #[cfg(test)]
            pacer_clock: None,
            #[cfg(test)]
            frame_clock: None,
            frame_time: None,
            schedule_pending: false,
            frame_in_hand: false,
            wheeled: false,
            wheeling: false,
            wheel_until: opened,
            ink_stands_in: false,
            painted_zoom: 0.0,
            ink: None,
            auto: AutoCopy::default(),
            auto_ticket: if offscreen {
                ClipTicket::at_sequence(0)
            } else {
                ClipTicket::now()
            },
            picture_notice: None,
            auto_copy: options.auto_copy,
            copy_back: None,
            shared_output: SharedOutput::default(),
            row_copies: row_copy::Copies::default(),
            copy_due: false,
            copy_after: opened,
            saved_copy: None,
            copy_hold: AUTO_COPY_HOLD,
            answers: Arc::new(Answers::default()),
            text,
            scan: Scan::default(),
            copy_text: |text, answer| copy_text_then("editor", text, answer),
            copying_text: None,
            text_feedback: None,
            open_address: |a| open_address_now("editor", a),
            copy_image: copy_image_now,
            png_copies: None,
            requests: Vec::new(),
            show: options.show,
            closed: false,
            opened,
            first_frame: None,
            save_running: None,
            saving_to: None,
            saves_out: 0,
            failed_save: false,
            closing: false,
            open_steps: [window_ms, target_ms, image_ms, 0.0],
            #[cfg(test)]
            lose_paints: (0, 0),
            #[cfg(test)]
            fail_paint: false,
            #[cfg(test)]
            fail_flatten: false,
            #[cfg(test)]
            fail_timer: None,
            #[cfg(test)]
            test_picker_cancelled: None,
            #[cfg(test)]
            test_save_path: None,
            #[cfg(test)]
            hold_read_back: false,
            #[cfg(test)]
            save_gate: None,
            #[cfg(test)]
            release_at_join: None,
            #[cfg(test)]
            scheduled: None,
            #[cfg(test)]
            presented: None,
            #[cfg(test)]
            frame_ms: Vec::new(),
            backdrop: snip_render::Backdrop::new(0.0),
            toast: None,
            copied: CopiedCheck::default(),
            chip_copies: CopyFades::new(animations),
            animations,
            flyout_motion: Appearing::new(
                snip_render::FLYOUT,
                animations,
                snip_render::same_flyout,
            ),
            row_looks: BarLooks::new(animations),
            flyout_looks: FlyoutLooks::new(animations),
            zoom_glide: None,
            trace: EditorTrace::for_window(),
            trace_input_count: 0,
            trace_first_input_qpc: None,
            trace_last_input_qpc: None,
            trace_woke_qpc: None,
            trace_trigger: EditorTrigger::Direct,
            picker_leaving: None,
            tip_motion: Appearing::new(snip_render::TIP, animations, |_, _| true),
            zoom_chip_motion: Appearing::new(snip_render::TIP, animations, |_, _| true),
            words_motion: Appearing::new(snip_render::TIP, animations, Highlights::same_scan),
            chips_motion: snip_render::ChipAnimations::new(animations),
            row_motion: Appearing::new(snip_render::BLEND, animations, |a, b| {
                a.controls.len() == b.controls.len()
                    && a.controls
                        .iter()
                        .zip(&b.controls)
                        .all(|(x, y)| x.id == y.id)
            }),
            acrylic: options.acrylic.unwrap_or_else(snip_win::acrylic_allowed),
            acrylic_fixed: options.acrylic.is_some(),
            sizing: false,
            flyout_scene: None,
            pinned_scene: None,
            pinned_backdrop: snip_render::Backdrop::new(0.0),
            under: Vec::new(),
            #[cfg(test)]
            flyout_scenes: Cell::new(0),
            toast_backdrop: snip_render::Backdrop::new(0.0),
            toast_scene: None,
            #[cfg(test)]
            toast_scenes: 0,
            question: None,
            question_motion: Appearing::new(snip_render::DIALOG, animations, unsaved::same),
            question_looks: BarLooks::new(animations),
            question_backdrop: snip_render::Backdrop::new(0.0),
            scan_glow: None,
        };
        let editor = Editor {
            state: Box::new(RefCell::new(state)),
            share: None,
        };
        {
            let mut s = editor.state.borrow_mut();
            s.fit();
            s.open_at_width();
            s.sync_handle_scale();
            // The first frame, before the window shows: it opens with its content.
            s.paint_now()?;
            s.first_frame = Some(s.opened.elapsed());
            s.open_steps[3] = s.opened.elapsed().as_secs_f64() * 1000.0;
        }
        if !offscreen {
            let ptr = &raw const *editor.state as isize;
            // SAFETY: `ptr` points to the boxed state, which outlives the window: the pointer
            // is cleared before the window is destroyed and before the state is freed.
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr) };
        }
        Ok(editor)
    }

    /// Quit must consult this editor while a save can still change its clean point,
    /// even if Undo has taken it back to the previous one.
    pub fn is_modified(&self) -> bool {
        self.state.try_borrow().is_ok_and(|s| s.is_modified())
    }

    pub(crate) fn captured(&self, area: Option<Rect>, parts: crate::overlay_window::Retained) {
        self.state.borrow_mut().captured_parts = parts;
        self.state.borrow_mut().capture_area = area.filter(|r| r.width() > 0 && r.height() > 0);
    }

    pub(crate) fn track_capture(&self, id: u64) {
        self.state.borrow_mut().capture = Some(id);
    }

    pub(crate) fn capture_id(&self) -> Option<u64> {
        let s = self.state.try_borrow().ok()?;
        s.capture.filter(|_| !s.closed)
    }

    pub(crate) fn show_capture(&self) {
        if let Ok(mut s) = self.state.try_borrow_mut() {
            s.bring_forward("Open");
        }
    }

    /// Quit and sign-out both protect edits, fileless pastes and failed first saves.
    pub(crate) fn needs_save_on_exit(&self) -> bool {
        self.state.try_borrow().map_or(true, |s| {
            !s.closed && (s.is_modified() || s.needs_file(true))
        })
    }

    /// Stamp of this editor's unsaved work, or `None` when it has none.
    pub(crate) fn unsaved_stamp(&self) -> Option<u64> {
        use std::hash::{Hash, Hasher};
        let Ok(s) = self.state.try_borrow() else {
            return Some(u64::MAX);
        };
        if s.closed || !(s.is_modified() || s.needs_file(true)) {
            return None;
        }
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (s.hwnd.0 as isize).hash(&mut h);
        s.markup.doc.revision().hash(&mut h);
        s.markup.label_stamp().hash(&mut h);
        s.saves_out.hash(&mut h);
        s.failed_save.hash(&mut h);
        Some(h.finish())
    }

    /// Brings the window forward and asks to close it when Core or the session ends.
    /// True when the window closed; false while the question asks ([`Editor::asking`]),
    /// when the user cancelled, a save failed, or the window is busy (inside a dialog of
    /// its own).
    pub fn ask_close(&self) -> bool {
        let Ok(mut s) = self.state.try_borrow_mut() else {
            return false;
        };
        if s.closed {
            return true;
        }
        if s.closing {
            // Core quits or the session ends: the file is waited for.
            s.finish_closing(true);
            return s.closed;
        }
        s.bring_forward("ask_close");
        s.close_asked(true);
        // No message to the window brought this, so nothing else paints the question.
        if !s.closed {
            s.after_message();
        }
        s.closed
    }

    /// Whether the unsaved-changes question waits for an answer (or the window is busy
    /// inside a dialog of its own).
    pub fn asking(&self) -> bool {
        self.state.try_borrow().map_or(true, |s| s.asking())
    }

    /// Waits for the background saves still running and takes their answers, closing the
    /// window that only waited for them; false when one of them failed (the window says so).
    pub fn settle_saves(&self) -> bool {
        let Ok(mut s) = self.state.try_borrow_mut() else {
            return false;
        };
        let saved = s.finish_saves();
        if s.closing {
            s.finish_closing(saved);
        }
        saved
    }

    /// Whether the window, hidden already, only waits for its save to close. It comes back
    /// when that save fails.
    pub fn is_closing(&self) -> bool {
        self.state
            .try_borrow()
            .is_ok_and(|s| s.closing && !s.closed)
    }

    /// Whether the window is still open (the user has not closed it).
    pub fn is_open(&self) -> bool {
        self.state.try_borrow().map_or(true, |s| !s.closed)
    }

    /// The window's handle.
    pub fn hwnd(&self) -> isize {
        self.state.try_borrow().map_or(0, |s| s.hwnd.0 as isize)
    }

    /// The window's title.
    pub fn title(&self) -> String {
        self.state
            .try_borrow()
            .map(|s| window_title(s.file.as_deref()))
            .unwrap_or_default()
    }

    /// Where the open's time went ([`State::open_steps`]).
    #[cfg(test)]
    pub(crate) fn open_steps(&self) -> [f64; 4] {
        self.state.borrow().open_steps
    }

    /// How long opening took, to the first frame presented.
    pub fn first_frame(&self) -> Option<Duration> {
        self.state.try_borrow().ok().and_then(|s| s.first_frame)
    }

    /// The active tool.
    pub fn tool(&self) -> Tool {
        self.state
            .try_borrow()
            .map_or(Tool::Select, |s| s.markup.tools.tool())
    }

    /// Whether a press on the canvas or a control is under way.
    pub fn pressed(&self) -> bool {
        self.state.try_borrow().is_ok_and(|s| s.markup.pressed())
    }

    /// The number of objects in the drawing, and whether one is being drawn or moved.
    pub fn drawing(&self) -> (usize, bool) {
        self.state.try_borrow().map_or((0, false), |s| {
            (
                s.markup.doc.objects().count(),
                s.markup.tools.in_progress().is_some(),
            )
        })
    }

    /// What the toast under the command row says, while it shows.
    pub fn toast(&self) -> Option<String> {
        let s = self.state.try_borrow().ok()?;
        s.toast_shown().map(|t| t.message.text.to_string())
    }

    /// Its picture was pinned to the screen: the toast under the command row says "Pinned
    /// to screen", with the Pin glyph. Nothing while the window is busy.
    pub fn say_pinned(&self) {
        if let Ok(mut s) = self.state.try_borrow_mut() {
            s.show_toast(ToastKind::Pinned, snip_render::TOAST_TEXT_PINNED.into());
        }
    }

    /// Its picture could not be pinned: the same toast says so.
    pub fn say_pin_failed(&self) {
        if let Ok(mut s) = self.state.try_borrow_mut() {
            s.show_toast(ToastKind::Problem, PIN_FAILED.into());
        }
    }

    /// What "Pin to screen" pins: the picture on the graphics card, its drawing, the part
    /// shown (the crop, else all of it, in picture pixels) and where that part is on the
    /// screen now (physical pixels, as the view shows it at its zoom). `None` while the
    /// window is busy or has no picture on the graphics card.
    pub fn pin_source(&self) -> Option<PinSource> {
        let mut s = self.state.try_borrow_mut().ok()?;
        let framed = if s.markup.doc.frame().is_some() {
            Some(s.frame_input(RowRead::Wait, None)?)
        } else if s.markup.doc.spotlight().is_some() {
            Some(SaveInput::Ready(s.output_pixels()?))
        } else {
            None
        };
        let image = s.image.clone()?;
        let part = s.markup.doc.crop().unwrap_or_else(|| s.full());
        let view = s.view();
        let corner = |x: i32, y: i32| {
            view.point(PointF {
                x: x as f32,
                y: y as f32,
            })
        };
        let (a, b) = (corner(part.left, part.top), corner(part.right, part.bottom));
        let mut origin = POINT { x: 0, y: 0 };
        // SAFETY: our window; `origin` is a live local.
        let _ = unsafe { ClientToScreen(s.hwnd, &mut origin) };
        let shown = Rect {
            left: origin.x + a.x.round() as i32,
            top: origin.y + a.y.round() as i32,
            right: origin.x + b.x.round() as i32,
            bottom: origin.y + b.y.round() as i32,
        };
        let shown = if framed.is_some() {
            outer_px(s.shown()).translate(origin.x, origin.y)
        } else {
            shown
        };
        Some(PinSource {
            opened_picture: framed.is_some() || s.text.opened_picture,
            framed,
            image,
            picture: Arc::clone(&s.picture),
            drawing: s.markup.doc.copy_for_painting(),
            part,
            shown,
        })
    }

    /// A copy of the drawing, for tests.
    pub fn document(&self) -> snip_draw::Document {
        self.state.try_borrow().map_or_else(
            |_| snip_draw::Document::new(Size { w: 0, h: 0 }),
            |s| s.markup.doc.clone(),
        )
    }

    /// The window point (client pixels) of the selected shape's rotation handle.
    pub fn rotation_handle(&self) -> Option<Point> {
        let s = self.state.try_borrow().ok()?;
        let snip_draw::Object::Shape(shape) = s.markup.selected_object()? else {
            return None;
        };
        let (handle, _) = snip_draw::rotation_handle(shape, s.markup.tools.handle_scale());
        let q = s.view().point(handle);
        Some(Point {
            x: q.x.floor() as i32,
            y: q.y.floor() as i32,
        })
    }

    /// The crop applied to the picture, in picture pixels.
    pub fn crop(&self) -> Option<Rect> {
        self.state
            .try_borrow()
            .ok()
            .and_then(|s| s.markup.doc.crop())
    }

    /// The zoom: screen pixels per picture pixel.
    pub fn zoom(&self) -> f32 {
        self.state.try_borrow().map_or(1.0, |s| s.zoom.factor)
    }

    /// For tests: the picture is saved to `path` in the background, once `gate` says so.
    #[cfg(test)]
    pub(crate) fn save_slowly_for_tests(&self, path: &Path, gate: std::sync::mpsc::Receiver<()>) {
        let mut s = self.state.borrow_mut();
        s.save_gate = Some(gate);
        assert!(s.save_to(path.to_path_buf(), ImageFormat::Png, Saving::Background));
    }

    /// Leave the completed write in the editor's inbox.
    #[cfg(test)]
    pub(crate) fn join_writer_for_tests(&self) {
        self.state.borrow_mut().join_save();
    }

    #[cfg(test)]
    pub(crate) fn save_on_close_for_tests(&self, path: &Path) {
        self.state.borrow_mut().test_save_path = Some(path.to_owned());
        self.answer_question_for_tests(snip_win::CloseChoice::Save);
    }

    /// For tests: the drawing gets an unsaved redaction.
    #[cfg(test)]
    pub(crate) fn mark_modified_for_tests(&self) {
        self.state
            .borrow_mut()
            .markup
            .doc
            .add(snip_draw::Object::Redaction(snip_draw::Redaction {
                rect: RectF {
                    left: 10.0,
                    top: 10.0,
                    right: 40.0,
                    bottom: 40.0,
                },
            }));
    }

    /// The window rectangle (client pixels) of command-row, flyout or colour picker's bar
    /// button `id`, of the picker's open menu's item `id`, or of the unsaved question's
    /// button `id` while it asks.
    pub fn control_rect(&self, id: ControlId) -> Option<Rect> {
        let s = self.state.try_borrow().ok()?;
        let bar = s
            .markup
            .shown_toolbar()
            .and_then(|b| b.controls.iter().find(|c| c.id == id));
        let flyout = s
            .markup
            .flyout
            .as_ref()
            .and_then(|f| f.controls.iter().find(|c| c.id == id));
        let picker = s.picker.as_ref().and_then(|k| {
            let items = k.bar.menu.items.iter().filter(|_| k.bar.menu_open());
            k.bar.controls.iter().chain(items).find(|c| c.id == id)
        });
        let question = s
            .question
            .as_ref()
            .and_then(|q| q.bar.controls.iter().find(|c| c.id == id));
        bar.or(flyout).or(picker).or(question).map(|c| c.rect)
    }

    /// The colour picker's bar, while the picker is the tool.
    pub fn picker_bar(&self) -> Option<Bar> {
        let s = self.state.try_borrow().ok()?;
        s.picker.as_ref().map(|k| k.bar.clone())
    }

    /// The colour the magnifier shows in its middle cell, while it shows.
    pub fn magnifier_centre(&self) -> Option<[u8; 4]> {
        let s = self.state.try_borrow().ok()?;
        let (_, cells) = s.magnifier.as_ref()?;
        let mid = MAGNIFIER_CELLS / 2;
        cells.pixel(mid, mid)
    }

    /// The open flyout's kind.
    pub fn flyout(&self) -> Option<FlyoutKind> {
        let s = self.state.try_borrow().ok()?;
        s.markup.flyout.as_ref().map(|f| f.kind)
    }

    /// Whether the flyout showing is acrylic, over the canvas under it.
    pub fn flyout_acrylic(&self) -> bool {
        self.state
            .try_borrow()
            .is_ok_and(|s| s.markup.flyout.is_some() && s.flyout_scene.is_some())
    }

    /// Whether the flyout showing is still opening (it fades in and slides).
    pub fn flyout_opening(&self) -> bool {
        self.state
            .try_borrow()
            .is_ok_and(|s| s.flyout_reveal().is_some())
    }

    /// The window point (client pixels) over picture pixel `at`.
    pub fn window_point(&self, at: PointF) -> Option<Point> {
        let s = self.state.try_borrow().ok()?;
        let q = s.view().point(at);
        Some(Point {
            x: q.x.floor() as i32,
            y: q.y.floor() as i32,
        })
    }

    /// The last frame's pixels, for tests (premultiplied BGRA), painted whole again first.
    pub fn read_back(&self) -> Option<Bitmap> {
        let mut s = self.state.try_borrow_mut().ok()?;
        s.whole = true;
        let mut target = s.target.take()?;
        let painted = s.paint_into(&mut target, None);
        let pixels = painted.ok().and_then(|()| target.read_back().ok());
        let _ = target.present();
        s.target = Some(target);
        pixels
    }

    /// The capture's auto-save ended after this window opened from its card: a window
    /// still without a file takes `path` and its name in the title (More then offers Save
    /// over it); one the user has saved meanwhile keeps its own. Whether the drawing counts
    /// as modified does not change: the file holds the picture the window opened with.
    pub fn file_saved(&self, path: PathBuf) {
        let hwnd = {
            let Ok(mut s) = self.state.try_borrow_mut() else {
                return;
            };
            if s.closed || s.file.is_some() {
                return;
            }
            s.file = Some(path);
            s.file_framed = false;
            s.hwnd
        };
        let title = HSTRING::from(self.title());
        // SAFETY: our window, on this thread; the string lives through the call.
        let _ = unsafe { SetWindowTextW(hwnd, &title) };
    }

    /// Turns the automatic copy of edits on or off (`auto_copy_edits` changed).
    pub fn set_auto_copy(&self, on: bool) {
        if let Ok(mut s) = self.state.try_borrow_mut() {
            s.auto_copy = on;
            if !on {
                s.cancel_pending_picture();
            }
        }
    }

    /// Whether solid lines over a word or a code hide it (`[text] pen_hides_words` changed):
    /// the codes' chips show again, or go.
    pub fn set_pen_hides(&self, on: bool) {
        if let Ok(mut s) = self.state.try_borrow_mut() {
            s.text.set_pen_hides(on);
            s.schedule();
        }
    }

    #[cfg(test)]
    pub(crate) fn pen_hides(&self) -> bool {
        self.state.borrow().text.pen_hides()
    }

    /// The colour picker's "Copy on click" and its format, from the settings (they changed,
    /// or the toggle was turned in another window, the overlay's or an editor's); the
    /// picker's bar shows the toggle so.
    pub fn set_picker_options(&self, copy_on_click: bool, format: PickerCopyFormat) {
        if let Ok(mut s) = self.state.try_borrow_mut() {
            s.picker_copy_on_click = copy_on_click;
            s.picker_copy_format = format;
            if s.picker.is_some() {
                s.picker_bar_again();
                s.schedule();
            }
        }
    }

    /// Pin to screen (`[screenshots] pins`), from the settings: off, the "..." menu has no
    /// "Pin to screen" (an open one closes) and Ctrl+T does nothing.
    pub fn set_pins(&self, on: bool) {
        if let Ok(mut s) = self.state.try_borrow_mut()
            && s.pins != on
        {
            s.pins = on;
            if matches!(
                s.markup.flyout.as_ref().map(|f| f.kind),
                Some(FlyoutKind::More { .. })
            ) {
                s.markup.close_flyout();
                s.schedule();
            }
        }
    }

    /// What the window asks Core to do, since the last call.
    pub fn take_requests(&self) -> Vec<EditorRequest> {
        self.state
            .try_borrow_mut()
            .map(|mut s| std::mem::take(&mut s.requests))
            .unwrap_or_default()
    }

    /// Core could not open the screenshots folder this window asked for
    /// ([`EditorRequest::OpenFolder`]): the window says so in its toast, as the clip window
    /// says its own.
    pub fn folder_failed(&self) {
        if let Ok(mut s) = self.state.try_borrow_mut()
            && !s.closed
        {
            s.show_toast(ToastKind::Problem, FOLDER_FAILED.into());
        }
    }

    /// The handle to wait on before the next frame, when one waits for the display.
    pub fn frame_waits(&self) -> Option<HANDLE> {
        let s = self.state.try_borrow().ok()?;
        if s.closed || !s.deferred {
            return None;
        }
        s.pacer
            .cooldown_handle()
            .or_else(|| s.target.as_ref().and_then(Target::frame_waitable))
    }

    /// Paints the frame that waits, when `signalled` is this window's handle from
    /// [`Editor::frame_waits`] (whose signal the wait took), or `None` (the wait timed out),
    /// or the swap chain is ready anyway.
    pub fn on_frame(&self, signalled: Option<HANDLE>) {
        self.on_frame_timed(signalled, Instant::now(), None);
    }

    /// Like [`Editor::on_frame`], reusing the loop's `woke` timestamp and carrying `woke_qpc`
    /// when the editor's frame trace is on.
    pub fn on_frame_timed(&self, signalled: Option<HANDLE>, woke: Instant, woke_qpc: Option<i64>) {
        let Ok(mut s) = self.state.try_borrow_mut() else {
            return;
        };
        if s.closed || !s.deferred {
            return;
        }
        if let Some(cd) = s.pacer.cooldown_handle() {
            // An armed VRR drag cooldown timer is exclusive: foreign wakes (e.g. a toast or
            // second editor), early wait timeouts, and a stale timer wake whose handle was
            // rearmed during message draining must not fall into the waitable Ready/Timeout
            // branches or consume the newly armed deadline. Only a due cooldown wake (at or
            // past the current deadline within `DUE_SLACK`) may fire it.
            let trigger = if signalled == Some(cd) && s.pacer.cooldown_due(woke) {
                s.pacer.take_cooldown();
                Some(EditorTrigger::Cooldown)
            } else if signalled.is_none() && s.pacer.cooldown_due(woke) {
                s.pacer.disarm_cooldown();
                Some(EditorTrigger::Timeout)
            } else {
                None
            };
            let Some(trigger) = trigger else {
                return;
            };
            if s.pacer.is_vrr_active() && s.driven() {
                s.present_immediate_next = true;
            }
            if s.trace.is_some() {
                s.trace_trigger = trigger;
                s.trace_woke_qpc = woke_qpc.or_else(|| Some(vblank_guard::qpc_now()));
            }
            s.paint_logged(false);
            return;
        }
        let mine = s.target.as_ref().and_then(Target::frame_waitable);
        let (trigger, took_signal) = if signalled.is_some() && signalled == mine {
            (Some(EditorTrigger::Signal), true)
        } else if signalled.is_none() {
            (Some(EditorTrigger::Timeout), false)
        } else if s.target.as_mut().is_some_and(Target::frame_ready) {
            (Some(EditorTrigger::Ready), true)
        } else {
            (None, false)
        };
        if let Some(trigger) = trigger {
            if trigger == EditorTrigger::Signal {
                if s.waitable_stale {
                    // Drain any extra semaphore credits released by prior SyncInterval=0
                    // retirements so a transition back to waitable animation pacing cannot
                    // burst back-to-back frames inside one refresh.
                    let _ = s.target.as_mut().map(Target::frame_ready);
                    if !s.pacer.is_vrr_active() {
                        s.waitable_stale = false;
                    }
                }
                if s.show && !s.pacer.is_vrr_active() {
                    let hwnd = s.hwnd;
                    s.pacer.ensure_nominal(hwnd);
                    if s.pacer.on_signal_wake(woke) {
                        let (sample, comp) = s.sample_for_stretch();
                        let _ =
                            s.pacer
                                .observe_stretch(woke, sample, comp, vblank_guard::qpc_freq());
                    }
                }
            }
            if s.trace.is_some() {
                s.trace_trigger = trigger;
                s.trace_woke_qpc = woke_qpc.or_else(|| Some(vblank_guard::qpc_now()));
            }
            s.paint_logged(took_signal);
        }
    }

    /// Follows a graphics reset another window saw first (Core calls it when the shared
    /// renderer's [`Renderer::generation`] changed): the swap chain and the picture are made
    /// again on the new device and the window repaints. Nothing when they are on the
    /// device in use.
    pub fn follow_device(&self) {
        let Ok(mut s) = self.state.try_borrow_mut() else {
            return;
        };
        if s.closed || !s.needs_recovery() {
            return;
        }
        // A reset this editor handled can bring Core back here in
        // the same turn. Preserve the retry if this device is not ready.
        if let Some((after, generation)) = s.recover_after
            && generation == s.renderer.generation()
            && s.frame_now() < after
        {
            return;
        }
        if s.recover() {
            s.paint_logged(false);
        }
    }
}

impl Drop for Editor {
    fn drop(&mut self) {
        self.cancel_share();
        let (hwnd, closed) = {
            let mut s = self.state.borrow_mut();
            s.cancel_foreground_helper();
            // Quit drops a clean editor directly. Its save may have answered
            // before the automatic copy's hold ended.
            if !s.closed && s.saved_copy.is_some() {
                s.flush_closing_copy();
            }
            // A manual copy can still be assembling its rows.
            s.row_copies.finish();
            // Core may end next: a file asked for is written first.
            s.join_save();
            (s.hwnd, s.closed)
        };
        if !closed && hwnd != HWND::default() {
            // SAFETY: our window, on its own thread; the state pointer is cleared first so
            // no message reaches the state while it is destroyed.
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(hwnd);
            }
        }
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(lp) = crate::ime::focus(hwnd, msg, wp, lp) else {
        return LRESULT(0);
    };
    // SAFETY: GWLP_USERDATA is 0 or the pointer `Editor` stored: its `RefCell<State>`,
    // which outlives the window (the pointer is cleared before the window is destroyed and
    // before the state is freed). All of this runs on the thread that owns both.
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<State>;
        if msg == WM_DPICHANGED
            && let Some(cell) = ptr.as_ref()
        {
            snip_win::invalidate_monitors_cache();
            let Some(change) = snip_win::message_data::dpi_change(wp, lp) else {
                return LRESULT(0);
            };
            let Ok(mut state) = cell.try_borrow_mut() else {
                return DefWindowProcW(hwnd, msg, wp, lp);
            };
            state.dpi_changing(change.scale);
            drop(state);
            if let Some(r) = change.place {
                // With the state free, so the WM_GETMINMAXINFO and WM_SIZE this sends reach
                // it: the least size at the new scale holds, and the size is recorded.
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if let Ok(mut state) = cell.try_borrow_mut() {
                state.dpi_changed();
                crate::ime::sync(hwnd, &state.markup, msg, wp, || state.view());
            }
            return LRESULT(0);
        }
        if let Some(cell) = ptr.as_ref()
            && let Ok(mut state) = cell.try_borrow_mut()
        {
            let result = state.handle(msg, wp, lp);
            crate::ime::sync(hwnd, &state.markup, msg, wp, || state.view());
            if let Some(result) = result {
                return result;
            }
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

impl State {
    // ---------- Geometry ----------

    fn px(&self, dip: f32) -> i32 {
        dip_to_px(dip, self.scale)
    }

    /// The client area, window pixels.
    fn client_rect(&self) -> Rect {
        Rect {
            left: 0,
            top: 0,
            right: self.client.w as i32,
            bottom: self.client.h as i32,
        }
    }

    fn full(&self) -> Rect {
        Rect {
            left: 0,
            top: 0,
            right: self.picture.size.w as i32,
            bottom: self.picture.size.h as i32,
        }
    }

    /// The part of the picture shown: all of it while cropping, else the crop.
    fn visible(&self) -> Rect {
        if self.crop.is_some() {
            return self.full();
        }
        self.markup.doc.crop().unwrap_or_else(|| self.full())
    }

    fn canvas(&self) -> Rect {
        canvas_area(self.client, self.px(COMMAND_ROW_DIP))
    }

    fn shown(&self) -> RectF {
        shown_rect(self.pan, self.zoom, self.output_size())
    }

    /// From picture pixels to window pixels.
    fn view(&self) -> ViewTransform {
        if let Some(v) = self.painted_view() {
            return v;
        }
        if let Some(sheet) = self.sheet() {
            return snip_render::frame::view(sheet, self.pan, self.zoom.factor);
        }
        let v = self.visible();
        ViewTransform {
            scale: self.zoom.factor,
            offset: PointF {
                x: self.pan.x - v.left as f32 * self.zoom.factor,
                y: self.pan.y - v.top as f32 * self.zoom.factor,
            },
        }
    }

    /// The picture point under window pixel `p` (its centre).
    fn picture_at(&self, p: Point) -> PointF {
        self.view().to_picture(PointF {
            x: p.x as f32 + 0.5,
            y: p.y as f32 + 0.5,
        })
    }

    /// Whether window pixel `p` shows the picture.
    fn on_picture(&self, p: Point) -> bool {
        let at = PointF {
            x: p.x as f32 + 0.5,
            y: p.y as f32 + 0.5,
        };
        let s = if self.sheet().is_some() {
            self.on_screen(self.visible())
        } else {
            self.shown()
        };
        self.picture_area().contains(p)
            && at.x >= s.left
            && at.x < s.right
            && at.y >= s.top
            && at.y < s.bottom
    }

    /// The crop rectangle on screen.
    fn crop_on_screen(&self) -> Option<Rect> {
        self.crop.map(|c| round_px(self.on_screen(c)))
    }

    /// Picture rectangle `r` (picture pixels) where it shows, in window pixels.
    fn on_screen(&self, r: Rect) -> RectF {
        let v = self.view();
        let a = v.point(PointF {
            x: r.left as f32,
            y: r.top as f32,
        });
        let b = v.point(PointF {
            x: r.right as f32,
            y: r.bottom as f32,
        });
        RectF {
            left: a.x,
            top: a.y,
            right: b.x,
            bottom: b.y,
        }
    }

    /// The crop rectangle painted at `at` (on screen) and, while the crop tool comes on or
    /// goes, how it looks then (`None`: in full): the crop tool's, or the one that went
    /// while its marks and dim fade out. Settled (`at` `None`), the crop tool's only.
    fn crop_painted(&self, at: Option<Instant>) -> Option<(Rect, Option<CropLook>)> {
        let look = at.and_then(|now| self.crop_motion.look(now));
        let r = match self.crop {
            Some(r) => r,
            None => look.and(self.crop_gone)?,
        };
        Some((round_px(self.on_screen(r)), look))
    }

    /// The zoom that fits the picture in the window ("Best fit").
    fn fit_zoom(&self) -> Zoom {
        let area = self.frame_area();
        let picture = self.output_size();
        let mut viewport = fit_viewport(area, self.scale);
        if self.narrow_panel() {
            // The reservation includes the gap on the panel side. Even a
            // panorama wider than the manual zoom floor allows must fit.
            viewport.w = (area.right - area.left - self.px(12.)).max(1) as u32;
            let across = viewport.w as f32 / picture.w.max(1) as f32;
            return Zoom {
                factor: Zoom::fit(picture, viewport).factor.min(across),
            };
        }
        Zoom::fit(picture, viewport)
    }

    /// Zooms to fit the window and centres the picture, at once.
    fn fit(&mut self) {
        self.zoom_glide = None;
        self.zoom = self.fit_zoom();
        self.fitted = true;
        self.pan = PointF { x: 0.0, y: 0.0 };
        self.clamp();
        self.spot_view_changed();
        self.whole = true;
        self.sync_zoom_slider();
    }

    /// A tall picture opens fitted to the window's width with its top at the canvas's
    /// top ([`Zoom::fit_width`]). "Best fit" stays what it is.
    fn open_at_width(&mut self) {
        let Some(zoom) =
            Zoom::fit_width(self.output_size(), fit_viewport(self.canvas(), self.scale))
        else {
            return;
        };
        self.zoom = zoom;
        self.fitted = false;
        // As far down as the picture's top may go: the canvas's top.
        self.pan.y = f32::MAX;
        self.clamp();
        self.sync_zoom_slider();
    }

    /// The open zoom flyout's slider and percentage show the zoom as it is now.
    fn sync_zoom_slider(&mut self) {
        let fit = self.fit_zoom().factor;
        let factor = self.zoom.factor;
        if let Some(f) = &mut self.markup.flyout {
            let percent = (factor * 100.0).round() as u32;
            f.set_zoom(zoom_slider_position(factor, fit), percent);
        }
    }

    /// The zoom slider pressed or dragged at `x`: the zoom its position stands for, about
    /// the canvas's centre, at once.
    fn zoom_slide(&mut self, x: i32) {
        let Some(s) = self
            .markup
            .flyout
            .as_ref()
            .filter(|f| f.kind == FlyoutKind::Zoom)
            .and_then(|f| f.slider)
        else {
            return;
        };
        let factor = zoom_at_slider(s.value_at(x), self.fit_zoom().factor);
        if factor != self.zoom.factor {
            let (z, pan) = self.zoom.set(factor, self.canvas_centre(), self.pan);
            self.set_view(z, pan);
        }
    }

    /// The arrow keys on the zoom slider: `n` zoom steps (as Ctrl+plus and Ctrl+minus)
    /// about the canvas's centre, kept between best fit and maximum zoom, the slider's
    /// ends.
    fn zoom_slider_step(&mut self, n: i32) {
        let fit = self.fit_zoom().factor;
        let factor = (self.zoom.factor * ZOOM_STEP.powi(n)).clamp(fit, MAX_ZOOM);
        self.zoom_slider_to(factor);
    }

    /// Home and End on the zoom slider: best fit, or maximum zoom (`end`), its ends.
    fn zoom_slider_end(&mut self, end: bool) {
        let factor = if end {
            MAX_ZOOM
        } else {
            self.fit_zoom().factor
        };
        self.zoom_slider_to(factor);
    }

    fn zoom_slider_to(&mut self, factor: f32) {
        if factor != self.zoom.factor {
            let (z, pan) = self.zoom.set(factor, self.canvas_centre(), self.pan);
            self.set_view(z, pan);
        }
    }

    fn clamp(&mut self) {
        let v = self.output_size();
        let shown = (v.w as f32 * self.zoom.factor, v.h as f32 * self.zoom.factor);
        let area = self.frame_area();
        self.pan = clamp_pan(self.pan, shown, area);
        if self.narrow_panel() && shown.0 <= area.width() as f32 {
            // Leave a small image where it was. Move a larger one only
            // until its right edge clears the panel.
            let centred = clamp_pan(self.pan, shown, self.canvas());
            self.pan.x = centred.x.min((area.right as f32 - shown.0).floor());
        }
    }

    /// Zooms by `n` steps around window point `around`, at once.
    fn zoom_by(&mut self, n: i32, around: PointF) {
        let (z, pan) = self.zoom.step(n, around, self.pan);
        if n < 0 && z.factor > self.zoom.factor {
            // Zoom out from an automatic fit below the manual minimum.
            return;
        }
        self.set_view(z, pan);
    }

    /// The zoom and pan shown at `now`: where a zoom glides ([`ZoomGlide`]), else the
    /// window's own.
    fn shown_view_at(&self, now: Instant) -> (Zoom, PointF) {
        let to = (self.zoom, self.pan);
        let Some(g) = self.zoom_glide else { return to };
        let t = now.saturating_duration_since(g.since).as_secs_f32() / ZOOM_GLIDE.as_secs_f32();
        glide_view(g.from, to, snip_render::glide(t.min(1.0)))
    }

    /// Whether a zoom still glides at `now`.
    fn zoom_gliding(&self, now: Instant) -> bool {
        self.zoom_glide
            .is_some_and(|g| now.saturating_duration_since(g.since) < ZOOM_GLIDE)
    }

    /// `change` changes the zoom (a zoom button, its key, Fit): it glides there from what
    /// shows now, over [`ZOOM_GLIDE`] (at once with Windows' "Animation effects" off).
    /// Input uses where it lands from now on.
    fn glide(&mut self, change: impl FnOnce(&mut State)) {
        let now = Instant::now();
        let from = self.shown_view_at(now);
        let origin = self.visible();
        let before = self.zoom.factor;
        change(self);
        self.glide_from(from, origin, now);
        if self.zoom.factor != before {
            self.show_zoom_chip();
        }
    }

    /// The zoom changed: the chip says the new percentage at once, fading in if it was not
    /// showing, and stays [`ZOOM_CHIP_HOLD`] after the last step that changed what it says.
    /// A step within the same percentage (the slider's every move) costs a comparison.
    fn show_zoom_chip(&mut self) {
        let c = self.canvas();
        let percent = (self.zoom.factor * 100.0).round() as u32;
        let key = (percent, c, self.scale);
        if self.zoom_chip.is_some() && self.zoom_chip_key == Some(key) {
            return;
        }
        self.zoom_chip_key = Some(key);
        // Its bottom sits ZOOM_CHIP_ABOVE_DIP over the canvas's bottom edge: the tooltip's
        // own gap below `top` is taken off.
        let bottom = c.bottom - self.px(ZOOM_CHIP_ABOVE_DIP) + self.px(6.0);
        // The old text's buffer, written again.
        let mut text = match self.zoom_chip.take().map(|t| t.text) {
            Some(Cow::Owned(s)) => s,
            _ => String::new(),
        };
        text.clear();
        let _ = std::fmt::Write::write_fmt(&mut text, format_args!("{percent}%"));
        self.zoom_chip = Some(tooltip_above(
            text,
            (c.left + c.right) / 2,
            (bottom, bottom),
            self.scale,
            c,
        ));
        self.zoom_chip_until = self.frame_now() + ZOOM_CHIP_HOLD;
        if !self.arm_timer(ZOOM_CHIP_TIMER, ZOOM_CHIP_HOLD) {
            self.zoom_chip = None;
        }
    }

    /// The view glides from `from` (zoom and pan), shown at `since` for the part of the
    /// picture `origin`, to the window's own. The pan places the visible part's top-left,
    /// so when that part changed (the crop tool on or off, a crop undone) the old pan is
    /// first moved to the new part's top-left: the glide starts from what showed.
    fn glide_from(&mut self, from: (Zoom, PointF), origin: Rect, since: Instant) {
        let (zoom, pan) = from;
        let v = self.visible();
        let from = (
            zoom,
            PointF {
                x: pan.x + (v.left - origin.left) as f32 * zoom.factor,
                y: pan.y + (v.top - origin.top) as f32 * zoom.factor,
            },
        );
        if self.animations && from != (self.zoom, self.pan) {
            self.zoom_glide = Some(ZoomGlide { from, since });
        }
    }

    /// A zoom or a scroll: only the canvas changes, the command row stays (the closest safe step to
    /// `Present1`'s scroll rectangle). A zoom
    /// gliding stops where it lands.
    fn set_view(&mut self, zoom: Zoom, pan: PointF) {
        self.stop_frame_motion();
        self.zoom_glide = None;
        let zoomed = zoom.factor != self.zoom.factor;
        let previous = self.pan;
        self.zoom = zoom;
        self.pan = pan;
        self.clamp();
        // A wheel turn against an edge must not strand the picture at
        // the panel's fit when it closes.
        self.fitted &= !zoomed
            && self.narrow_panel()
            && (self.pan == previous || zoom.factor < crate::editor::MIN_ZOOM);
        self.spot_view_changed();
        self.parts.push(self.canvas());
        self.sync_zoom_slider();
        if zoomed {
            self.show_zoom_chip();
        }
    }

    fn canvas_centre(&self) -> PointF {
        let c = self.canvas();
        PointF {
            x: (c.left + c.right) as f32 / 2.0,
            y: (c.top + c.bottom) as f32 / 2.0,
        }
    }

    // ---------- Messages ----------

    fn handle(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        if snip_win::invalidate_monitors_if_changed(msg, wp.0) {
            self.pacer.invalidate_display();
        }
        self.sync_handle_scale();
        let saves_ok = self.read_answers(msg == WM_EDITOR_WAKE);
        if self.closed {
            // Its save's answer closed the window: nothing of it is left to act on.
            return Some(LRESULT(0));
        }
        self.poll_copy();
        if msg == WM_EDITOR_WAKE && self.share_watch.is_some() {
            self.requests.push(EditorRequest::PollShare);
        }
        // Losing the activation comes before any paste in another window: a held copy goes
        // now. Before the unsaved question, which takes most messages while it asks.
        if msg == WM_ACTIVATE {
            self.pacer.clear_fixed_backoff();
            if (wp.0 & 0xffff) as u32 == WA_INACTIVE {
                self.spot_cancel();
                self.fire_held_copy(true);
            }
        }
        if msg == WM_TIMER && wp.0 == AUTO_COPY_TIMER {
            self.fire_held_copy(false);
            return Some(LRESULT(0));
        }
        if let Some(result) = self.question_message(msg, wp, lp) {
            if !self.closed {
                self.after_message();
            }
            return result;
        }
        let result = match msg {
            _ if crate::ime::message(self.hwnd, &mut self.markup, msg, wp, lp).is_some() => {
                Some(LRESULT(0))
            }
            WM_GETOBJECT => return self.automation_object(wp, lp),
            crate::uia::WM_UIA_ACT => {
                self.automation_act(wp.0, lp.0 as i32);
                Some(LRESULT(0))
            }
            WM_EDITOR_WAKE => Some(LRESULT(0)),
            WM_EDITOR_FOREGROUND_DONE => {
                self.on_foreground_done(wp.0, lp.0 != 0);
                Some(LRESULT(0))
            }
            WM_ERASEBKGND => Some(LRESULT(1)),
            WM_PAINT => {
                // SAFETY: our window; the content is DirectComposition's, nothing to paint.
                let _ = unsafe { ValidateRect(Some(self.hwnd), None) };
                Some(LRESULT(0))
            }
            WM_SIZE => {
                self.resized();
                Some(LRESULT(0))
            }
            WM_GETMINMAXINFO => {
                self.min_size(lp);
                Some(LRESULT(0))
            }
            WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED => {
                if msg == WM_SETTINGCHANGE {
                    self.hover_time_ms = snip_win::mouse_hover_time().as_millis() as u32;
                    self.animations_changed(snip_win::animations_enabled());
                }
                let contrast = snip_render::contrast::heard(msg, &mut self.contrast_seen);
                if contrast || snip_win::is_theme_change(msg, lp.0) {
                    self.theme_changed();
                }
                None
            }
            WM_DISPLAYCHANGE => {
                self.pacer.invalidate_display();
                None
            }
            WM_ENTERSIZEMOVE => {
                self.sizing = true;
                None
            }
            WM_EXITSIZEMOVE => {
                self.sizing = false;
                if self.acrylic
                    && let Some(f) = &self.markup.flyout
                    && self.canvas_scene_stale(self.scene_area(), self.flyout_scene.as_ref(), &[])
                {
                    self.parts.push(f.rect);
                }
                self.pacer.check_monitor_changed(self.hwnd);
                None
            }
            WM_POWERBROADCAST => {
                // The energy saver may have come on or gone off.
                self.acrylic_changed();
                self.schedule();
                None
            }
            WM_SETCURSOR if (lp.0 & 0xffff) as u32 == HTCLIENT => {
                self.set_cursor();
                Some(LRESULT(1))
            }
            WM_LBUTTONDOWN => {
                self.left_down(client_point(lp), Self::mods(wp));
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE => {
                self.mouse_move(client_point(lp), Self::mods(wp), wp.0);
                Some(LRESULT(0))
            }
            WM_LBUTTONUP => {
                self.left_up(client_point(lp), Self::mods(wp));
                Some(LRESULT(0))
            }
            WM_RBUTTONDOWN => Some(LRESULT(0)),
            WM_RBUTTONUP => {
                self.right_up(client_point(lp));
                Some(LRESULT(0))
            }
            WM_MBUTTONDOWN => {
                self.note_trace_input();
                self.hide_tooltip();
                if !self.pressing {
                    self.pan_drag = Some((client_point(lp), self.pan));
                    self.press();
                }
                Some(LRESULT(0))
            }
            WM_MBUTTONUP => {
                self.note_trace_input();
                if let Some((from, pan)) = self.pan_drag.take() {
                    self.pan_to(from, pan, client_point(lp));
                    self.release();
                }
                Some(LRESULT(0))
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                self.wheel(msg == WM_MOUSEHWHEEL, wp, lp, self.frame_now());
                Some(LRESULT(0))
            }
            WM_MOUSELEAVE => {
                self.spot_move(None);
                self.tracking_leave = false;
                self.markup.hover(None);
                if let Some(k) = &mut self.picker {
                    k.bar.hover(None);
                }
                self.scan.shared.chip_hover = None;
                self.scan.shared.hover(&self.text, None);
                self.hide_tooltip();
                self.hide_magnifier();
                Some(LRESULT(0))
            }
            WM_KILLFOCUS | WM_CANCELMODE => {
                self.spot_cancel();
                None
            }
            WM_CAPTURECHANGED => {
                if !self.releasing && lp.0 != self.hwnd.0 as isize {
                    self.capture_lost();
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wp.0 == scan_glow::SCAN_GLOW_TIMER => {
                self.scan_glow_due();
                Some(LRESULT(0))
            }
            WM_TIMER if wp.0 == TOOLTIP_TIMER => {
                if let Some(after) = self.tooltip_after {
                    let wait = after.saturating_duration_since(self.frame_now());
                    if wait.is_zero() {
                        self.show_tooltip();
                    } else {
                        // A previous button's tick survived KillTimer. Even if restarting
                        // fails, never show this button's tip before its own hover time.
                        self.arm_timer(TOOLTIP_TIMER, wait);
                    }
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wp.0 == ZOOM_CHIP_TIMER => {
                if self.zoom_chip.is_none() || self.timer_due(ZOOM_CHIP_TIMER, self.zoom_chip_until)
                {
                    // SAFETY: our window and timer.
                    let _ = unsafe { KillTimer(Some(self.hwnd), ZOOM_CHIP_TIMER) };
                    self.zoom_chip = None;
                    if self.scan.chips_overflow {
                        self.scan.chips_for = None;
                    }
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wp.0 == WHEEL_TIMER => {
                if !self.wheeling || self.timer_due(WHEEL_TIMER, self.wheel_until) {
                    // SAFETY: our window and timer.
                    let _ = unsafe { KillTimer(Some(self.hwnd), WHEEL_TIMER) };
                    if std::mem::take(&mut self.wheeling) {
                        // The settled frame: the picture with its fine interpolation.
                        self.parts.push(self.canvas());
                    }
                    if self.pacer.is_vrr_active() {
                        self.pacer.note_burst_settled(
                            compositor_stats::detailed_counts_for_target(self.pacer.target_key()),
                        );
                    }
                    if let Some(trace) = &mut self.trace {
                        trace.flush();
                    }
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wp.0 == CHECK_TIMER => {
                self.arm_check_timer();
                Some(LRESULT(0))
            }
            WM_TIMER if wp.0 == TOAST_TIMER => {
                // SAFETY: our window and timer.
                let _ = unsafe { KillTimer(Some(self.hwnd), TOAST_TIMER) };
                self.toast_frame();
                Some(LRESULT(0))
            }
            // Polled above.
            WM_TIMER if wp.0 == COPY_TIMER => Some(LRESULT(0)),
            // schedule checks the deadline. An early or stale timer
            // message cannot start a second recovery or cancel this one.
            WM_TIMER if wp.0 == RECOVERY_TIMER => Some(LRESULT(0)),
            WM_TIMER if wp.0 == CLOSING_TIMER => {
                let ended = |t: &std::thread::JoinHandle<()>| t.is_finished();
                if self.closing && self.save_running.as_ref().is_none_or(ended) {
                    self.finish_closing(true);
                }
                Some(LRESULT(0))
            }
            WM_CHAR if self.markup.editing_label() || self.markup.format_field() => {
                self.markup.label_char(wp.0 as u16);
                Some(LRESULT(0))
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let vk = (wp.0 & 0xffff) as u16;
                let ctrl = key_down(VK_CONTROL.0);
                // Ignore disabled pinning before a shortcut can finish a caption.
                if ctrl && vk == u16::from(b'T') && !self.pins {
                    return Some(LRESULT(0));
                }
                let shift = key_down(VK_SHIFT.0);
                // The key's flags: Alt held (the context code), and a key held down.
                let mods = ArrowMods {
                    ctrl,
                    shift,
                    alt: lp.0 & (1 << 29) != 0,
                };
                let repeat = lp.0 & (1 << 30) != 0;
                // The colour picker's bar first, as on the overlay (Alt+Down comes as a
                // system key).
                // Then the keyboard focus's keys (the command row, the flyout, the arrows).
                let menu = self.markup.caption_menu_key(vk);
                if menu && ctrl {
                    self.markup.dismiss_caption_menu();
                    self.flyout_focus = None;
                }
                if menu && !ctrl {
                    if vk == VK_ESCAPE.0 {
                        self.markup.dismiss_caption_menu();
                        self.flyout_focus = None;
                    } else {
                        self.focus_key(vk, mods, repeat);
                    }
                    Some(LRESULT(0))
                } else if vk == 0x79 && shift && !ctrl && self.markup.editing_label() {
                    self.context_menu_by_key();
                    Some(LRESULT(0))
                } else if let Some(effect) = self.markup.label_key(
                    vk,
                    ctrl,
                    shift,
                    mods.alt
                        || (ctrl
                            && key_down(windows::Win32::UI::Input::KeyboardAndMouse::VK_MENU.0)),
                ) {
                    self.auto.note(effect);
                    Some(LRESULT(0))
                } else if (!ctrl && self.picker_key(vk, shift, msg == WM_SYSKEYDOWN))
                    || self.focus_key(vk, mods, repeat)
                {
                    self.hide_tooltip();
                    Some(LRESULT(0))
                } else if msg == WM_SYSKEYDOWN {
                    None
                } else {
                    match editor_key(vk, ctrl) {
                        Some(EditorKey::Copy)
                            if self.markup.copy_as_png_file(shift)
                                && !mods.alt
                                && self.crop.is_none()
                                && self.picker.is_none()
                                && !self.markup.editing_label()
                                && !self.markup.format_field() =>
                        {
                            if !repeat {
                                self.hide_tooltip();
                                self.finish_drag();
                                self.copy_by_hand(true);
                            }
                            Some(LRESULT(0))
                        }
                        Some(k) => {
                            self.hide_tooltip();
                            self.key(k);
                            Some(LRESULT(0))
                        }
                        None => None,
                    }
                }
            }
            // The context-menu key or Shift+F10, which Windows turns into this message
            // with no point; a right click is the window's own (WM_RBUTTONUP).
            WM_CONTEXTMENU if lp.0 as i32 == -1 => {
                self.hide_tooltip();
                self.context_menu_by_key();
                Some(LRESULT(0))
            }
            WM_CLOSE => {
                // If this message brought the failure of an export, leave
                // the error visible even when the original is already safe.
                if saves_ok || self.is_modified() || self.file.is_none() {
                    self.close_asked(false);
                }
                Some(LRESULT(0))
            }
            _ => None,
        };
        if !self.closed {
            self.after_message();
        }
        result
    }

    fn mods(wp: WPARAM) -> Mods {
        // MK_SHIFT.
        Mods {
            shift: wp.0 & 0x4 != 0,
        }
    }

    /// The tools place the rotation handle in picture pixels: as many to a DIP as the zoom
    /// and the monitor's scale make.
    fn sync_handle_scale(&mut self) {
        let per_dip = self.scale as f32 / 100.0 / self.zoom.factor.max(f32::EPSILON);
        self.markup.update_handle_scale(per_dip);
    }

    /// After each message: the automatic copy, then the frame.
    fn after_message(&mut self) {
        self.invalidate_share();
        self.place_frame_panel();
        if self.copying_text.is_some() && !self.markup.scan_text_on() {
            self.dismiss_scan_feedback();
        }
        if let Some(text) = self.markup.take_caption_copy() {
            self.ask_text_copy(&text, CopyConfirmation::Caption);
        }
        self.sync_handle_scale();
        let pressed = self.markup.pressed() || self.crop_drag.is_some();
        let before = self.auto;
        let mut go = self.auto.settle(self.auto_copy, pressed);
        if !go && self.auto_copy && self.copy_back.is_some() && self.auto != before {
            // A newer step while the last one's picture is still on the graphics card (the
            // step made a copy wanted): that picture never reaches the clipboard, this
            // one goes instead.
            go = self.auto.answered();
        }
        // A newer step while a copy is held: the wait starts again, for the newest picture.
        go |= self.copy_due && self.auto != before;
        if go || self.auto != before {
            self.auto_ticket = ClipTicket::now();
            if self
                .saved_copy
                .as_ref()
                .is_some_and(|(revision, _)| *revision != self.markup.doc.revision())
            {
                self.saved_copy = None;
            }
        }
        if go {
            self.auto_copy_soon();
        }
        if self.automation.is_some() {
            self.sync_automation();
        }
        self.schedule();
        self.wheeled = false;
    }

    fn press(&mut self) {
        self.pressing = true;
        if self.show {
            // SAFETY: our window, on its thread.
            unsafe { SetCapture(self.hwnd) };
            if self.press_boost.is_none() {
                self.press_boost = snip_render::ClockBoost::start();
            }
        }
    }

    fn release(&mut self) {
        self.pressing = false;
        self.press_boost = None;
        self.pacer.disarm_cooldown();
        if self.pacer.is_vrr_active() {
            self.pacer
                .note_burst_settled(compositor_stats::detailed_counts_for_target(
                    self.pacer.target_key(),
                ));
        }
        if let Some(trace) = &mut self.trace {
            trace.flush();
        }
        if self.show {
            self.releasing = true;
            // SAFETY: plain call; it sends WM_CAPTURECHANGED, which `releasing` marks ours.
            let _ = unsafe { ReleaseCapture() };
            self.releasing = false;
        }
    }

    /// The capture went elsewhere mid-press (another window took it, Alt+Tab): what the
    /// press was doing is dropped.
    fn capture_lost(&mut self) {
        let pressed = std::mem::take(&mut self.pressing);
        self.spot_cancel();
        if !pressed && !self.markup.pressed() {
            return;
        }
        self.press_boost = None;
        self.pacer.disarm_cooldown();
        if let Some(id) = self.scan.chip_press.take() {
            self.chip_look(id, ControlState::Normal);
        }
        let e = self.markup.capture_lost();
        self.auto.note(e);
        if let Some(d) = self.crop_drag.take() {
            self.crop = Some(d.original);
        }
        self.pan_drag = None;
        if let Some(k) = &mut self.picker {
            k.pressed = false;
        }
        self.markup.refresh_toolbar();
        self.unpress_buttons(None);
    }

    /// Ends any press under way as a lost capture does, and lets go of the capture: before
    /// a modal dialog, whose loop takes the capture while this window's state is busy (so
    /// its WM_CAPTURECHANGED never reaches [`State::capture_lost`]), and on a lost release.
    fn end_press(&mut self) {
        if !self.pressing && !self.markup.pressed() {
            return;
        }
        self.capture_lost();
        self.release();
    }

    fn left_down(&mut self, p: Point, mods: Mods) {
        self.note_trace_input();
        self.hide_tooltip();
        self.row_focus = None;
        self.flyout_focus = None;
        if self.pressing {
            return;
        }
        if !self.markup.keeps_label(p, self.picture_at(p)) {
            self.auto.note(self.markup.finish_label(true));
        }
        // The colour picker's bar, as on the overlay: a press anywhere else while its menu is
        // open only closes the menu; one on the bar acts on release.
        if let Some(k) = &mut self.picker
            && k.bar.menu_open()
            && !over_bar(&k.bar, p)
        {
            k.bar.click(p);
            return;
        }
        let on_controls = self.markup.over_controls(p);
        let flyout_open = self.markup.flyout.is_some();
        // Pressing a panel control takes over from keyboard placement.
        // Toolbar commands decide what to do with the light on release.
        if on_controls
            && let Some(f) = &self.markup.flyout
            && matches!(f.kind, FlyoutKind::Spotlight(_))
            && f.rect.contains(p)
        {
            self.spot_cancel();
        }
        if !on_controls && self.spot_down(p, mods.shift) {
            return;
        }
        if !on_controls
            && !flyout_open
            && let Some(k) = &mut self.picker
            && over_bar(&k.bar, p)
        {
            k.pressed_on = k.bar.hit(p);
            if let Some(id) = k.pressed_on
                && let Some(c) = k.bar.controls.iter_mut().find(|c| c.id == id)
                && c.state != ControlState::Checked
            {
                c.state = ControlState::Pressed;
            }
            k.pressed = true;
            self.press();
            return;
        }
        // A QR chip, under the controls: its buttons act on release.
        if !on_controls
            && !self.markup.caption_menu_open()
            && let Some((_, button)) = self.chip_at(p)
        {
            self.markup.close_flyout();
            self.scan.chip_press = button;
            if let Some(id) = button {
                self.chip_look(id, ControlState::Pressed);
            }
            self.press();
            return;
        }
        // The crop rectangle's handles, under the controls.
        if self.crop.is_some() && !on_controls {
            if self.markup.close_flyout() {
                return;
            }
            if let (Some(on_screen), Some(original)) = (self.crop_on_screen(), self.crop) {
                let reach = self.px(8.0);
                if let Some(handle) = crop_handle_at(on_screen, p, reach) {
                    self.crop_drag = Some(CropDrag {
                        handle,
                        from: self.picture_at(p),
                        original,
                    });
                    self.press();
                }
            }
            return;
        }
        // The colour picker picks on the picture (a press while a flyout is open only closes
        // it, as for every tool).
        if self.markup.tools.tool() == Tool::ColorPicker && !on_controls && !flyout_open {
            if self.on_picture(p) {
                self.pick(p);
            }
            return;
        }
        let at = self.picture_at(p);
        let on_picture = self.on_picture(p);
        if on_picture && !mods.shift {
            self.markup.check_text_click(p, at, &self.layout);
        }
        let route = self
            .markup
            .route_canvas(p, at, on_picture, PointerKind::Down, mods);
        self.press();
        // Never on a window that does not show (tests): the history is the real pointer's.
        self.ink = (self.show && self.markup.inking()).then(|| {
            InkTrail::new(MovePoint {
                at: self.to_screen(p),
                time: snip_win::message_time(),
            })
        });
        match route {
            Route::ToTool(e) => self.auto.note(e),
            Route::ToToolbar(id) => {
                if let Some(bar) = self.markup.shown_toolbar_mut()
                    && let Some(c) = bar.controls.iter_mut().find(|c| c.id == id)
                    && c.state != ControlState::Checked
                {
                    c.state = ControlState::Pressed;
                }
            }
            Route::ToFlyout(id @ (ControlId::Thickness | ControlId::BlurStrength)) => {
                self.click_flyout(id, p);
            }
            Route::ToFlyout(ControlId::ZoomLevel) => self.zoom_slide(p.x),
            Route::ToFlyout(ControlId::SpotItem(
                item @ (snip_render::SpotItem::Dim | snip_render::SpotItem::Blur),
            )) => self.spot_item(item, p),
            Route::ToFlyout(ControlId::FrameItem(item @ snip_render::FrameItem::Slider(_))) => {
                self.frame_item(item, p)
            }
            Route::ToText => self.select_words(p, true),
            Route::ToFlyout(_) | Route::ToSelection | Route::Swallowed => {}
        }
    }

    fn pan_to(&mut self, from: Point, pan: PointF, p: Point) {
        let to = PointF {
            x: pan.x + (p.x - from.x) as f32,
            y: pan.y + (p.y - from.y) as f32,
        };
        if to != self.pan {
            self.set_view(self.zoom, to);
        }
    }

    fn crop_to(&mut self, d: CropDrag, p: Point) {
        let now = self.picture_at(p);
        let dx = (now.x - d.from.x).round() as i32;
        let dy = (now.y - d.from.y).round() as i32;
        self.crop = Some(drag_crop(d.original, d.handle, dx, dy, self.full()));
    }

    /// `buttons` is the message's MK_ flags.
    fn mouse_move(&mut self, p: Point, mods: Mods, buttons: usize) {
        self.note_trace_input();
        let held = if self.pan_drag.is_some() {
            MK_MBUTTON
        } else {
            MK_LBUTTON
        };
        if (self.pressing || self.markup.pressed()) && buttons & held == 0 {
            // The release went elsewhere: a modal dialog or another window took the capture
            // while this one could not hear it. As for a lost capture, the press is dropped
            // (the overlay's handle_move does the same).
            self.end_press();
        }
        if !self.tracking_leave && self.show {
            let mut track = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.hwnd,
                dwHoverTime: 0,
            };
            // SAFETY: `track` is a live, complete TRACKMOUSEEVENT for our window.
            self.tracking_leave = unsafe { TrackMouseEvent(&mut track) }.is_ok();
        }
        if let Some((from, pan)) = self.pan_drag {
            self.pan_to(from, pan, p);
            return;
        }
        if let Some(d) = self.crop_drag {
            self.crop_to(d, p);
            return;
        }
        if self.mouse_light() {
            self.spot_move(Some(p));
            return;
        }
        if self.markup.inking() && self.ink.is_some() {
            self.add_ink(p, mods);
            return;
        }
        if self.markup.pressed() {
            let at = self.picture_at(p);
            match self
                .markup
                .route_canvas(p, at, false, PointerKind::Move, mods)
            {
                Route::ToTool(e) => self.auto.note(e),
                Route::ToFlyout(ControlId::Thickness | ControlId::BlurStrength) => {
                    let e = self.markup.slide(p.x, &self.layout);
                    self.auto.note(e);
                }
                Route::ToFlyout(ControlId::ZoomLevel) => self.zoom_slide(p.x),
                Route::ToFlyout(ControlId::SpotItem(
                    item @ (snip_render::SpotItem::Dim | snip_render::SpotItem::Blur),
                )) => self.spot_item(item, p),
                Route::ToFlyout(ControlId::FrameItem(item @ snip_render::FrameItem::Slider(_))) => {
                    self.frame_item(item, p)
                }
                Route::ToText => self.select_words(p, false),
                _ => {}
            }
            return;
        }
        if self.pressing {
            // A press on a QR chip: nothing follows the pointer.
            return;
        }
        // Nothing held: hover, the tooltip's wait, the colour picker's magnifier.
        self.markup.hover(Some(p));
        if self.spotting() {
            self.spot_move(Some(p));
        }
        let on_markup = self.markup.over_controls(p);
        // The picker's bar, under the flyouts; no tooltip while its menu is open.
        let on_picker = self.picker.as_mut().and_then(|k| {
            k.bar.hover((!on_markup).then_some(p));
            (!on_markup && !k.bar.menu_open())
                .then(|| k.bar.hit(p))
                .flatten()
        });
        // A QR chip's button looks hovered, unless the toolbar or the flyout lies over it.
        self.scan.shared.chip_hover = (!self.over_controls(p))
            .then(|| self.chip_at(p).and_then(|(_, b)| b))
            .flatten();
        let word_at = (self.markup.scan_text_on()
            && self.crop.is_none()
            && !self.over_controls(p)
            && self.chip_at(p).is_none()
            && self.on_picture(p))
        .then(|| self.picture_at(p));
        self.scan.shared.hover(&self.text, word_at);
        let on = self
            .markup
            .control_tip_at(p)
            .or_else(|| on_picker.map(TipTarget::Bar))
            .or_else(|| self.scan.shared.chip_hover.map(TipTarget::Chip))
            .or_else(|| {
                if self.markup.editing_label() && !self.over_controls(p) {
                    self.markup.grip_tip_at(p, self.picture_at(p))
                } else {
                    None
                }
            });
        if self.tip_warm.is_some_and(|r| !r.contains(p)) {
            self.tip_warm = None;
        }
        if on != self.resting {
            // Between buttons the bar stays warm.
            let warm = self.tip_warm;
            self.hide_tooltip();
            self.tip_warm = warm;
            self.resting = on;
            if on == Some(TipTarget::Markup(ControlId::ColorPick)) {
                self.prepare_picker();
            }
            if on.is_some() && warm.is_some() {
                // A tooltip showed on this bar: the next one replaces it at once.
                self.show_tooltip();
            } else if on.is_some() {
                let wait = Duration::from_millis(self.hover_time_ms.into());
                let after = self.frame_now() + wait;
                self.tooltip_after = self.arm_timer(TOOLTIP_TIMER, wait).then_some(after);
            }
        }
        let picking = self.markup.tools.tool() == Tool::ColorPicker;
        if !picking {
            self.painted = None;
        }
        if picking && self.on_picture(p) && !self.over_controls(p) {
            let at = self.picture_at(p);
            let px = Point {
                x: at.x.floor() as i32,
                y: at.y.floor() as i32,
            };
            let bounds = Rect {
                left: 0,
                top: 0,
                right: self.client.w as i32,
                bottom: self.client.h as i32,
            };
            let (pixels, origin) = self.painted(px);
            let mut cells = cells_around(&pixels, origin, px);
            // Only the loupe needs opaque swatches. Leave empty cells clear.
            for cell in cells.bgra.as_chunks_mut::<4>().0 {
                if matches!(cell[3], 1..=254) {
                    *cell = picker_colour(*cell);
                }
            }
            if self.magnifier.is_none() {
                self.magnifier_fade.enter(self.frame_now(), Duration::ZERO);
            }
            self.magnifier = Some((magnifier(p, bounds, self.scale), cells));
        } else {
            self.hide_magnifier();
        }
        self.show_live();
    }

    fn left_up(&mut self, p: Point, mods: Mods) {
        self.note_trace_input();
        if self.mouse_light() {
            self.spot_up(p, mods.shift);
            return;
        }
        if let Some(d) = self.crop_drag.take() {
            self.crop_to(d, p);
            self.release();
            return;
        }
        if let Some(k) = &mut self.picker
            && std::mem::take(&mut k.pressed)
        {
            for c in &mut k.bar.controls {
                if c.state == ControlState::Pressed {
                    c.state = ControlState::Normal;
                }
            }
            let response = if k.bar.hit(p) == k.pressed_on {
                k.bar.click(p)
            } else {
                BarResponse::Ignored
            };
            k.bar.hover(Some(p));
            self.release();
            if let BarResponse::Activated(id) = response {
                self.picker_act(id);
            }
            return;
        }
        if let Some(id) = self.scan.chip_press.take() {
            self.release();
            self.chip_look(id, ControlState::Normal);
            if self.chip_at(p).and_then(|(_, b)| b) == Some(id) {
                self.click_chip(id);
            }
            return;
        }
        if !self.markup.pressed() {
            if self.pressing && self.pan_drag.is_none() {
                self.release();
            }
            return;
        }
        if self.markup.inking() && self.ink.is_some() {
            // The stroke first takes the path up to where it ends.
            self.add_ink(p, mods);
        }
        self.ink = None;
        let at = self.picture_at(p);
        let route = self
            .markup
            .route_canvas(p, at, false, PointerKind::Up, mods);
        self.release();
        self.unpress_buttons(Some(p));
        match route {
            Route::ToTool(e) => self.auto.note(e),
            Route::ToToolbar(id) => self.click_toolbar(id, mods.shift),
            Route::ToFlyout(ControlId::ZoomLevel) => self.zoom_slide(p.x),
            Route::ToFlyout(id) => {
                self.click_flyout(id, p);
                if let Some(active) = &mut self.spot {
                    active.slider = false;
                }
            }
            Route::ToSelection | Route::ToText | Route::Swallowed => {}
        }
        self.markup.refresh_toolbar();
        self.unpress_buttons(Some(p));
    }

    /// Adds to the stroke the pointer's positions up to the move message's `p` (window
    /// pixels), oldest first ([`InkTrail::take`]).
    fn add_ink(&mut self, p: Point, mods: Mods) {
        let origin = self.to_screen(Point { x: 0, y: 0 });
        let m = MovePoint {
            at: self.to_screen(p),
            time: snip_win::message_time(),
        };
        // Out of the window while its positions are routed (they are borrowed from it).
        let Some(mut ink) = self.ink.take() else {
            return;
        };
        for &q in ink.take(m, false, snip_win::move_history_into) {
            let q = Point {
                x: q.x - origin.x,
                y: q.y - origin.y,
            };
            let at = self.picture_at(q);
            if let Route::ToTool(e) =
                self.markup
                    .route_canvas(q, at, false, PointerKind::Move, mods)
            {
                self.auto.note(e);
            }
        }
        self.ink = Some(ink);
    }

    /// `p` (window pixels) in screen pixels.
    fn to_screen(&self, p: Point) -> Point {
        let mut pt = POINT { x: p.x, y: p.y };
        // SAFETY: our window; `pt` is a live local.
        let _ = unsafe { ClientToScreen(self.hwnd, &mut pt) };
        Point { x: pt.x, y: pt.y }
    }

    /// Buttons left pressed go back to rest, or hovered under `p`.
    fn unpress_buttons(&mut self, p: Option<Point>) {
        if let Some(bar) = self.markup.shown_toolbar_mut() {
            for c in &mut bar.controls {
                if c.state == ControlState::Pressed {
                    c.state = ControlState::Normal;
                }
            }
        }
        self.markup.hover(p);
    }

    fn right_up(&mut self, p: Point) {
        self.hide_tooltip();
        self.row_focus = None;
        self.flyout_focus = None;
        if self.mouse_light() {
            return self.spot_cancel();
        }
        self.leave_spot();
        if self.markup.holds_tool() {
            // The right button during a stroke drops it, as on the overlay.
            let e = self.markup.cancel();
            self.auto.note(e);
            return;
        }
        if !self.pressing
            && self.crop.is_none()
            && (self.markup.editing_label() || self.on_picture(p))
            && let Some(e) = self.markup.caption_context(
                p,
                self.picture_at(p),
                self.markup.doc.crop().unwrap_or(self.full()),
                &self.layout,
                None,
            )
        {
            self.auto.note(e);
            return;
        }
        if self.pressing || self.crop.is_some() || !self.on_picture(p) {
            return;
        }
        // In Scan text mode, on a word or a redaction: the text menu.
        if self.open_text_menu(p) {
            return;
        }
        let kind = self.context_kind();
        let anchor = Rect {
            left: p.x,
            top: p.y,
            right: p.x + 1,
            bottom: p.y + 1,
        };
        self.markup.show_flyout(kind, anchor, &self.layout);
    }

    /// A wheel message at `now`: a zoom (Ctrl) about the pointer or a scroll, at once. A
    /// zoom still gliding stops where it shows, and the wheel starts from there.
    fn wheel(&mut self, horizontal: bool, wp: WPARAM, lp: LPARAM, now: Instant) {
        self.note_trace_input();
        let delta = i32::from(((wp.0 >> 16) & 0xffff) as u16 as i16);
        if !horizontal && self.markup.format_wheel(delta) {
            self.hide_tooltip();
            return;
        }
        if matches!(self.resting, Some(TipTarget::Grip(..))) {
            self.hide_tooltip();
        }
        let keys = wp.0 & 0xffff;
        // The wheel's position is in screen coordinates.
        let at = client_point(lp);
        let mut pt = POINT { x: at.x, y: at.y };
        // SAFETY: our window; `pt` is a live local.
        let _ = unsafe { ScreenToClient(self.hwnd, &mut pt) };
        let ctrl = keys & 0x8 != 0;
        if !ctrl && !horizontal && self.spot_wheel(Point { x: pt.x, y: pt.y }, delta) {
            return;
        }
        self.wheeled = true;
        if self.zoom_glide.is_some() {
            (self.zoom, self.pan) = self.shown_view_at(now);
            self.zoom_glide = None;
            self.parts.push(self.canvas());
            self.sync_zoom_slider();
        }
        if self.show {
            // Never on a window that does not show (tests): no timer settles it there.
            if self.arm_timer(WHEEL_TIMER, WHEEL_SETTLE) {
                self.wheeling = true;
                self.wheel_until = now + WHEEL_SETTLE;
            } else if std::mem::take(&mut self.wheeling) {
                // A failed restart must not strand the picture in linear interpolation.
                self.parts.push(self.canvas());
            }
        }
        if ctrl && !horizontal {
            let n = notches(&mut self.wheel_rest, delta);
            if n != 0 {
                self.zoom_by(
                    n,
                    PointF {
                        x: pt.x as f32,
                        y: pt.y as f32,
                    },
                );
            }
            return;
        }
        let step = self.px(SCROLL_DIP) as f32 * delta as f32 / 120.0;
        let sideways = horizontal || keys & 0x4 != 0;
        let pan = if sideways {
            // WM_MOUSEHWHEEL: positive is to the right, so the picture moves left.
            let sign = if horizontal { -1.0 } else { 1.0 };
            PointF {
                x: self.pan.x + sign * step,
                y: self.pan.y,
            }
        } else {
            PointF {
                x: self.pan.x,
                y: self.pan.y + step,
            }
        };
        self.set_view(self.zoom, pan);
        // The tile three notches ahead, made by the time it shows. One at a time and up to
        // 4096 pixels wide: 66 MiB. Kept when the wheel stops short of it, for going on.
        if !sideways
            && step != 0.0
            && let Some(image) = &self.image
            && image.is_tiled()
            && image.size().w <= 4096
        {
            let canvas = self.canvas();
            let lead = 3 * self.px(SCROLL_DIP);
            let edge = if step < 0.0 {
                canvas.bottom + lead
            } else {
                canvas.top - lead
            };
            let y = self
                .view()
                .to_picture(PointF {
                    x: 0.0,
                    y: edge as f32,
                })
                .y;
            let part = self.visible();
            if (part.top as f32..part.bottom as f32).contains(&y) {
                image.prepare_row(y as u32);
            }
        }
    }

    fn key(&mut self, k: EditorKey) {
        self.auto.note(self.markup.finish_label(true));
        let cropping = self.crop.is_some();
        match k {
            EditorKey::Escape => {
                if self.spotting() {
                    return self.leave_spot();
                }
                if self.markup.close_flyout() {
                    self.markup.refresh_toolbar();
                } else if self.picker.is_some() {
                    // The picker's bar: its menu closes, else Back.
                    self.picker_key(VK_ESCAPE.0, false, false);
                } else if self.markup.holds_tool() {
                    let e = self.markup.cancel();
                    self.auto.note(e);
                } else if cropping {
                    self.end_crop(false);
                } else if self.markup.scan_text_on() {
                    // Scan text mode ends, its words and a scan under way with it.
                    self.drop_scan();
                }
            }
            EditorKey::Enter if cropping => self.end_crop(true),
            EditorKey::Enter => {
                if self.markup.flyout.is_none() {
                    self.picker_key(VK_RETURN.0, false, false);
                }
            }
            _ if cropping => {}
            // With words selected, Ctrl+C copies them (Copy selected text).
            EditorKey::Copy
                if self.markup.scan_text_on() && self.scan.shared.selected.is_some() =>
            {
                self.copy_selected_text();
            }
            EditorKey::Copy => {
                self.finish_drag();
                self.copy_by_hand(false);
            }
            EditorKey::SelectAll => {
                if self.markup.scan_text_on() {
                    self.select_all_words();
                }
            }
            EditorKey::SaveAs => {
                self.finish_drag();
                self.save_as(Saving::Background);
            }
            EditorKey::Pin if self.pins => {
                self.finish_drag();
                self.requests.push(EditorRequest::Pin);
            }
            EditorKey::Pin => {}
            EditorKey::Undo => self.history(true),
            EditorKey::Redo => self.history(false),
            EditorKey::Blur | EditorKey::Select => {
                self.leave_spot();
                let effect = if k == EditorKey::Blur {
                    self.markup.choose_blur(&self.layout)
                } else {
                    self.markup.choose_select(&self.layout)
                };
                if let Some(e) = effect {
                    self.auto.note(e);
                }
            }
            EditorKey::Fit => self.glide(State::fit),
            EditorKey::ZoomIn => self.glide(|s| s.zoom_by(1, s.canvas_centre())),
            EditorKey::ZoomOut => self.glide(|s| s.zoom_by(-1, s.canvas_centre())),
            EditorKey::Delete => {
                if self.markup.delete_selected() {
                    self.auto.note(Effect::Changed);
                    self.markup.refresh_toolbar();
                }
            }
        }
    }

    /// A tool's drag under way ends where it last went, as one undo step, before a copy or
    /// a save, so the output holds it.
    fn finish_drag(&mut self) {
        if self.dragging_light() {
            self.end_light(None, false, true);
        }
        let e = self.markup.finish_drag();
        if e == Effect::Changed {
            self.markup.refresh_toolbar();
        }
        self.auto.note(e);
    }

    /// Undo (`back`) or redo; a step that changed the crop shows the new part fitted.
    fn history(&mut self, back: bool) {
        if self.dragging_light() {
            self.spot_cancel();
            return;
        }
        let crop = self.markup.doc.crop();
        let old_spot = self.markup.doc.spotlight().cloned();
        let old = self.markup.doc.frame().cloned();
        let now = Instant::now();
        let before = self.frame_before(now);
        let e = if back {
            self.markup.undo()
        } else {
            self.markup.redo()
        };
        self.markup.refresh_toolbar();
        self.auto.note(e);
        if self.markup.doc.crop() != crop {
            self.crop_changed(crop);
        } else if old_spot.as_ref() != self.markup.doc.spotlight() {
            self.spot_history(false);
        } else if old.as_ref() != self.markup.doc.frame() {
            self.frame_history(before, now);
        }
    }

    /// An undo or redo changed the crop from `old`: the view glides to the new part
    /// fitted, and the words of the old one go.
    fn crop_changed(&mut self, old: Option<Rect>) {
        self.drop_scan();
        let now = Instant::now();
        let from = self.shown_view_at(now);
        let origin = match self.crop {
            Some(_) => self.full(),
            None => old.unwrap_or_else(|| self.full()),
        };
        self.fit();
        self.glide_from(from, origin, now);
    }

    fn click_toolbar(&mut self, id: ControlId, shift: bool) {
        if self.spotting() && id != ControlId::Spotlight {
            match id {
                ControlId::Undo | ControlId::Redo if self.dragging_light() => {
                    return self.history(id == ControlId::Undo);
                }
                ControlId::Copy | ControlId::SaveAs | ControlId::Share => self.finish_drag(),
                _ => {}
            }
            self.leave_spot();
        }
        if !matches!(id, ControlId::AddText | ControlId::Undo | ControlId::Redo) {
            self.auto.note(self.markup.finish_label(true));
        }
        match id {
            ControlId::Crop => self.start_crop(),
            ControlId::CropApply => self.end_crop(true),
            ControlId::CropCancel => self.end_crop(false),
            // A toggle: a second click ends Scan text mode.
            ControlId::ScanText if self.markup.scan_text_on() => self.leave_scan_text(),
            ControlId::ScanText => self.start_scan(),
            ControlId::CopyAllText => self.copy_all_text(),
            ControlId::CopySelectedText => self.copy_selected_text(),
            ControlId::QuickRedact => {
                self.markup.close_flyout();
                self.quick_redact();
            }
            ControlId::ColorPick => {
                // As a drawing tool does, the colour picker ends Scan text mode.
                self.markup.set_scan_text(false);
                self.markup.close_flyout();
                // Chosen again it has no flyout: picking goes on.
                if self.markup.tools.tool() != Tool::ColorPicker {
                    self.open_picker();
                }
            }
            ControlId::Spotlight => self.toggle_spot(),
            ControlId::Undo | ControlId::Redo if self.framing.is_some() || self.spot.is_some() => {
                self.markup.close_flyout();
                self.history(id == ControlId::Undo);
            }
            ControlId::Frame if self.markup.doc.frame().is_some() || self.frame_loading() => {
                self.toggle_flyout(FlyoutKind::Frame(self.frame_panel()));
            }
            ControlId::Frame => {
                self.markup.close_flyout();
                self.frame_item(snip_render::FrameItem::Toggle, Point { x: 0, y: 0 });
            }
            ControlId::Zoom => self.toggle_flyout(FlyoutKind::Zoom),
            ControlId::More => self.toggle_flyout(FlyoutKind::More {
                save: self.file.is_some(),
                pin: self.pins,
            }),
            ControlId::SaveAs => {
                self.markup.close_flyout();
                self.save_as(Saving::Background);
            }
            ControlId::Copy => {
                self.markup.close_flyout();
                self.copy_by_hand(self.markup.copy_as_png_file(shift));
            }
            ControlId::Share => self.request_share(),
            _ => {
                let crop = self.markup.doc.crop();
                if let Some(e) = self.markup.click_toolbar(id, &self.layout) {
                    self.auto.note(e);
                }
                if self.markup.doc.crop() != crop {
                    self.crop_changed(crop);
                }
            }
        }
    }

    fn expand_frame(&mut self) {
        self.leave_spot();
        self.markup
            .open_flyout_of(FlyoutKind::Frame(self.frame_panel()), &self.layout);
    }

    pub(super) fn toggle_frame(&mut self) {
        if self.spotting() {
            self.leave_spot();
            self.markup.close_flyout();
            self.flyout_focus = None;
        }
        self.auto.note(self.markup.finish_label(true));
        self.frame_item(snip_render::FrameItem::Toggle, Point { x: 0, y: 0 });
    }

    fn toggle_flyout(&mut self, kind: FlyoutKind) {
        let same = self
            .markup
            .flyout
            .as_ref()
            .is_some_and(|f| std::mem::discriminant(&f.kind) == std::mem::discriminant(&kind));
        if same {
            self.markup.close_flyout();
        } else {
            self.markup.open_flyout_of(kind, &self.layout);
            self.sync_zoom_slider();
        }
    }

    fn click_flyout(&mut self, id: ControlId, p: Point) {
        let close = |s: &mut State| {
            s.markup.close_flyout();
        };
        match id {
            ControlId::SpotItem(item) => self.spot_item(item, p),
            ControlId::FrameItem(item) => self.frame_item(item, p),
            ControlId::ZoomIn => {
                close(self);
                self.glide(|s| s.zoom_by(1, s.canvas_centre()));
            }
            ControlId::ZoomOut => {
                close(self);
                self.glide(|s| s.zoom_by(-1, s.canvas_centre()));
            }
            ControlId::ZoomFit => {
                close(self);
                self.glide(State::fit);
            }
            ControlId::ZoomActual => {
                close(self);
                self.glide(|s| {
                    let (z, pan) = s.zoom.set(1.0, s.canvas_centre(), s.pan);
                    s.set_view(z, pan);
                });
            }
            ControlId::MoreSave => {
                close(self);
                self.save_over_file(Saving::Background);
            }
            ControlId::MorePin => {
                close(self);
                self.requests.push(EditorRequest::Pin);
            }
            ControlId::MoreFolder => {
                close(self);
                self.requests.push(EditorRequest::OpenFolder);
            }
            ControlId::MoreSettings => {
                close(self);
                self.requests.push(EditorRequest::OpenSettings);
            }
            ControlId::MenuCopy | ControlId::MenuCopyPngFile => {
                close(self);
                self.copy_by_hand(id == ControlId::MenuCopyPngFile);
            }
            ControlId::MenuSaveAs => {
                close(self);
                self.save_as(Saving::Background);
            }
            ControlId::MenuDelete => {
                close(self);
                if self.markup.delete_selected() {
                    self.auto.note(Effect::Changed);
                    self.markup.refresh_toolbar();
                }
            }
            ControlId::MenuUndo => {
                close(self);
                self.history(true);
            }
            ControlId::MenuRedo => {
                close(self);
                self.history(false);
            }
            ControlId::TextMenu(item) => {
                close(self);
                self.text_menu_item(item);
            }
            ControlId::RemoveAllRedactions => {
                close(self);
                self.edit_redactions(|_, doc, _| remove_all_redactions(doc).into());
            }
            _ => {
                let e = self.markup.click_flyout(id, p, &self.layout);
                self.auto.note(e);
            }
        }
    }

    // ---------- Scan text ----------

    /// "Scan text" was clicked: Scan text mode starts, and unless the picture's words (as
    /// cropped now) are found or being found, that part of the picture goes to the
    /// recogniser. It is in memory already: nothing is read back.
    fn start_scan(&mut self) {
        if !self.text.enabled() {
            return;
        }
        self.markup.set_scan_text(true);
        let part = self.markup.doc.crop().unwrap_or_else(|| self.full());
        let found = matches!(
            self.text.state(),
            TextState::Running { .. } | TextState::Ready { .. }
        );
        if found && self.scan.part == Some(part) {
            // The words kept show again, none selected.
            self.scan.shared.deselect();
            return;
        }
        self.cancel_scan();
        let full = self.full();
        if part.is_empty() || part.intersect(&full) != Some(part) {
            warn!("text: the crop lies outside the picture");
            return;
        }
        self.scan.part = Some(part);
        self.scan.shared.origin = Some(Point {
            x: part.left,
            y: part.top,
        });
        let sink = self.text_sink();
        // The recognition thread crops and prepares transparent pixels ([`snip_ocr::Job::part`]).
        let crop = (part != full).then_some(part);
        if self
            .text
            .start_shared(Arc::clone(&self.picture), crop, &sink)
            .is_some()
        {
            self.markup.set_scanning(true);
            self.start_scan_glow();
        } else if let Some(status) = self.text.status() {
            // The recognition thread could not start.
            self.show_toast(status_kind(&status), status.into());
        }
    }

    /// "Scan text" clicked in Scan text mode: the mode ends, as when a drawing tool is
    /// picked. The words (or a scan under way) stay for this part, hidden and none
    /// selected, so Ctrl+C copies the picture again.
    fn leave_scan_text(&mut self) {
        self.dismiss_scan_feedback();
        self.markup.set_scan_text(false);
        self.scan.shared.deselect();
    }

    /// A recognition's result: kept only when it belongs to the scan running.
    /// Words get a selection hint. A QR chip speaks for itself.
    fn text_done(&mut self, mut done: Done) {
        let running =
            matches!(self.text.state(), TextState::Running { token } if *token == done.token);
        // Assign button IDs in reading order so grouped chips still act on their own code.
        done.qr
            .sort_unstable_by_key(|hit| (hit.rect.top, hit.rect.left));
        if !running {
            // Of an older or cancelled scan: dropped. The codes of the scan shown, read
            // after its words: their chips come now, with nothing said.
            if self.text.late_codes(done) {
                self.scan.chips_for = None;
                self.prepare_chips();
            }
            return;
        }
        self.text.finish(done);
        self.markup.set_scanning(false);
        self.end_scan_glow();
        self.scan.chips_for = None;
        let after = self
            .scan
            .shared
            .scan_done(&self.text, self.markup.scan_text_on());
        // Snipping Tool reference §7: QRCodeScanCompletedWithResults is for Narrator.
        // §5: keep TextActionsScansCompletedWithoutResults for an empty combined scan
        // and OcrScanNoTextDetected for text alone. Never suppress a recognition error.
        let qr_only = matches!(self.text.state(), TextState::Ready { text, qr, .. }
            if !qr.is_empty() && text.is_empty());
        let after = match after {
            AfterScan::Status(_) if qr_only => AfterScan::Quiet,
            other => other,
        };
        match after {
            AfterScan::Redact => self.apply_quick_redact(),
            AfterScan::Status(status) => {
                self.show_toast(status_kind(&status), status.into());
            }
            AfterScan::Hint => self.show_toast(ToastKind::Note, DRAG_TO_SELECT.into()),
            AfterScan::Quiet => {}
        }
        self.prepare_chips();
    }

    /// Places the QR chips just found and makes what their fade in needs (their shadows
    /// and the layer they fade in) before their first frame, painting nothing: their frames
    /// then only paint.
    fn prepare_chips(&mut self) {
        self.place_chips();
        if !self.chips_shown() || self.scan.chips.is_empty() {
            return;
        }
        let Some(target) = self.target.as_mut() else {
            return;
        };
        let reach = dip_to_px(SHADOW_REACH_DIP, self.scale);
        let (dark, accent, backdrop) = (self.dark, self.accent, &self.backdrop);
        let chips = &self.scan.chips;
        let prepared = target.begin().and_then(|mut p| {
            // Each once at its place, fully transparent: nothing shows.
            for c in chips {
                p.clip(RectF::from(grow(c.rect, reach)), |p| {
                    p.opacity_within(chip_layer(c, reach), 0.0, |p| {
                        paint_chip_with(p, c, None, dark, accent, backdrop, None, &[]);
                    });
                });
            }
            p.finish()
        });
        if let Err(e) = prepared {
            warn!("editor: cannot prepare the QR chips: {e}");
        }
    }

    /// Drops the picture's words, its chips and a scan under way, whose result is then
    /// dropped when it comes.
    fn cancel_scan(&mut self) {
        self.dismiss_scan_feedback();
        self.text.cancel();
        self.scan = Scan {
            shared: self.scan.shared.cleared(),
            ..Scan::default()
        };
        self.markup.set_scanning(false);
        self.end_scan_glow();
    }

    /// [`State::cancel_scan`], and Scan text mode ends.
    fn drop_scan(&mut self) {
        self.cancel_scan();
        self.markup.set_scan_text(false);
    }

    /// The words that show, and where their part's top-left lies (picture pixels): in
    /// Scan text mode only, outside the crop tool.
    fn shown_words(&self) -> Option<(&Recognised, &WordLines, Point)> {
        if !self.markup.scan_text_on() || self.crop.is_some() {
            return None;
        }
        match (self.text.state(), self.scan.shared.origin) {
            (TextState::Ready { text, lines, .. }, Some(origin)) if !text.is_empty() => {
                Some((text, lines, origin))
            }
            _ => None,
        }
    }

    /// The highlights that show ([`State::shown_words`]), shared, for their fades.
    fn shown_highlights(&self) -> Option<Highlights> {
        if !self.markup.scan_text_on() || self.crop.is_some() {
            return None;
        }
        match (self.text.state(), self.scan.shared.origin) {
            (TextState::Ready { text, lines, .. }, Some(origin)) if !text.is_empty() => {
                Some(Highlights {
                    words: Arc::clone(text),
                    lines: Arc::clone(lines),
                    selected: self.scan.shared.selected,
                    hovered: self.scan.shared.hovered,
                    origin,
                })
            }
            _ => None,
        }
    }

    /// Where highlights `h` paint, in window pixels: round all their words, in the canvas.
    fn highlights_area(&self, h: &Highlights) -> Option<Rect> {
        let r = self.words_view(h.origin).to_target(h.lines.area()?);
        grow(r, TEXT_LAYER_REACH_PX + 1).intersect(&self.canvas())
    }

    /// A press (`start`) or a drag to `p` in Scan text mode: the press selects the word
    /// under it (none off the words); the drag selects the words from the press's to the
    /// pointer's, in reading order.
    fn select_words(&mut self, p: Point, start: bool) {
        let at = self.picture_at(p);
        self.scan.shared.select_words(&self.text, at, start);
    }

    /// Ctrl+A in Scan text mode: every word is selected.
    fn select_all_words(&mut self) {
        self.scan.shared.select_all_words(&self.text);
    }

    /// Ctrl+C or "Copy selected text": the selected words go to the clipboard as text,
    /// those under a redaction as `[REDACTED]`.
    fn copy_selected_text(&mut self) {
        if let Some(copied) = self.scan.shared.selected_text(&self.text, &self.markup.doc) {
            self.copy_words(&copied);
        }
    }

    /// "Copy all text": every word goes to the clipboard as text. With none, the scan's
    /// status shows instead.
    fn copy_all_text(&mut self) {
        match self.scan.shared.all_text(&self.text, &self.markup.doc) {
            Some(Ok(all)) => self.copy_words(&all),
            Some(Err(status)) => self.show_toast(status_kind(&status), status.into()),
            None => {}
        }
    }

    /// Puts `text` on the clipboard, and the notice says so: "Text copied", as for a QR
    /// code's, so it tells from a copy of the picture.
    fn copy_words(&mut self, text: &str) {
        self.ask_text_copy(text, CopyConfirmation::Words);
    }

    /// The clipboard owner may have to retry. Keep the ticket of the edit
    /// waiting at the click so a later success cannot cancel a newer edit.
    fn ask_text_copy(&mut self, text: &str, feedback: CopyConfirmation) {
        let answers = Arc::clone(&self.answers);
        let hwnd = self.hwnd.0 as isize;
        self.text_feedback = Some(feedback);
        self.copying_text = Some(PendingText::ask(
            self.copy_text,
            text,
            self.auto_ticket,
            Some(Arc::new(move || answers.wake(hwnd))),
        ));
        // The queue may already have refused it, or a test answered inline.
        self.poll_text_copy();
    }

    fn poll_text_copy(&mut self) {
        let ticket = PendingText::take(&mut self.copying_text);
        if self.copying_text.is_some() {
            return;
        }
        let feedback = self.text_feedback.take();
        let Some(ticket) = ticket else { return };
        // A later manual picture would have discarded this text reply.
        // This success supersedes any picture confirmation still on its way.
        self.picture_notice = None;
        if ticket == self.auto_ticket {
            self.cancel_pending_picture();
            if matches!(feedback, Some(CopyConfirmation::Caption)) {
                self.auto.copied_by_hand();
            }
        }
        match feedback {
            Some(CopyConfirmation::Caption) => {
                self.markup.caption_copied();
            }
            Some(CopyConfirmation::Words) if self.markup.scan_text_on() => {
                self.show_toast(ToastKind::Done, QR_TEXT_COPIED.into());
            }
            Some(CopyConfirmation::Code(id))
                if self.shown_chips().iter().any(|c| c.copy.id == id) =>
            {
                self.confirm_copy(id);
            }
            Some(CopyConfirmation::Colour { button, colour })
                if self.picker.is_some()
                    && self.picked == colour
                    && self.picker_format.value_id() == button =>
            {
                info!("editor: colour value copied");
                self.confirm_copy(button);
            }
            _ => {}
        }
    }

    /// The requested copy still goes ahead. Drop its reply when this
    /// window closes or a manual picture takes its place.
    fn forget_text_reply(&mut self) {
        self.copying_text = None;
        self.text_feedback = None;
    }

    fn dismiss_scan_feedback(&mut self) {
        if matches!(
            self.text_feedback,
            Some(CopyConfirmation::Words | CopyConfirmation::Code(_))
        ) {
            self.text_feedback = None;
        }
    }

    /// A right-click at `p` on the picture in Scan text mode: on a redaction it opens the
    /// text menu with Remove redaction; on a recognised word, with Copy text, Select all
    /// and Redact text, that word selected first unless it already is. False elsewhere:
    /// the editor's own menu opens.
    fn open_text_menu(&mut self, p: Point) -> bool {
        if !self.markup.scan_text_on() {
            return false;
        }
        let at = self.picture_at(p);
        let Some(kind) = self.scan.shared.open_menu(&self.text, &self.markup.doc, at) else {
            return false;
        };
        self.markup.open_text_menu(kind, p, &self.layout);
        true
    }

    /// A click on the text menu's `item`, the menu already closed.
    fn text_menu_item(&mut self, item: TextMenuItem) {
        match item {
            TextMenuItem::CopyText => self.copy_selected_text(),
            TextMenuItem::SelectAll => self.select_all_words(),
            TextMenuItem::RedactText => self.redact_selected_text(),
            TextMenuItem::RemoveRedaction => {
                if let Some(at) = self.scan.shared.menu_at.take() {
                    self.edit_redactions(|_, doc, _| remove_redactions_at(doc, at).into());
                }
            }
        }
    }

    /// "Quick redact": with the picture's words in, their email addresses and phone numbers
    /// are covered at once (as the session's options say). A scan under way covers them
    /// when its result comes; with none, one starts first. A failed scan says why.
    fn quick_redact(&mut self) {
        // The picture is in memory: nothing is ever on its way to the recogniser.
        match self.scan.shared.quick_redact(&self.text, false) {
            QuickRedact::Now => self.apply_quick_redact(),
            QuickRedact::Waits => {}
            QuickRedact::Fails(message) => {
                self.show_toast(status_kind(&message), message.into());
            }
            QuickRedact::Scan => {
                self.start_scan();
                self.scan.shared.redact_when_ready =
                    matches!(self.text.state(), TextState::Running { .. });
            }
        }
    }

    /// Quick redact on the words found, its message in the notice. No word stays selected,
    /// so Ctrl+C copies the redacted picture.
    fn apply_quick_redact(&mut self) {
        self.scan.shared.deselect();
        let opts = self.markup.redact_options();
        self.edit_redactions(|text, doc, origin| text.quick_redact(doc, origin, opts).into());
    }

    /// Runs `edit` on the drawing with the scan's words and where their part's top-left lies
    /// in the picture (0, 0 with no scan: then there are no words either); what it changed
    /// repaints and its message shows in the notice.
    fn edit_redactions(
        &mut self,
        edit: impl FnOnce(&TextActions, &mut snip_draw::Document, PointF) -> Cow<'static, str>,
    ) {
        let at = self.scan.shared.drawing_origin();
        let text = &self.text;
        let (said, effect) = self.markup.edit_drawing(|doc| edit(text, doc, at));
        self.auto.note(effect);
        self.show_toast(redaction_kind(&said), said);
    }

    /// The text menu's "Redact text": a box over each line of the selected words, one undo
    /// step. The words are then no longer selected, so Ctrl+C copies the redacted picture.
    fn redact_selected_text(&mut self) {
        let Some(range) = self.scan.shared.deselect() else {
            return;
        };
        self.edit_redactions(|text, doc, origin| text.redact_selection(doc, origin, range).into());
    }

    /// A click on QR chip button `id`. Copy puts what the code says on the clipboard and
    /// the notice says so; the primary button (Open link, Send email, Call phone number)
    /// hands the code's text to Windows. The editor stays open: it is a normal window, and
    /// the program that opens comes in front of it.
    fn click_chip(&mut self, id: ControlId) {
        let hidden = self.hidden_rects();
        match qr_click(self.text.qr(), id, &hidden) {
            Some(QrClick::Copy(text)) => self.ask_text_copy(&text, CopyConfirmation::Code(id)),
            Some(QrClick::Open(address)) => {
                (self.open_address)(&address);
            }
            None => {}
        }
    }

    /// What hides the read picture's codes, in its pixels ([`TextActions::hidden_codes`]);
    /// none before a scan.
    fn hidden_rects(&self) -> Vec<RectF> {
        self.scan
            .shared
            .origin
            .map(|origin| self.text.hidden_codes(&self.markup.doc, origin))
            .unwrap_or_default()
    }

    /// What the chips' places depend on: the view, the canvas, the scale and which codes
    /// the drawing hides.
    fn chips_key(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        let v = self.view();
        (
            v.scale.to_bits(),
            v.offset.x.to_bits(),
            v.offset.y.to_bits(),
        )
            .hash(&mut h);
        // Hover and selection change the highlights, never the positions of words.
        (self.canvas(), self.scale).hash(&mut h);
        self.text.codes_key(&self.markup.doc).hash(&mut h);
        h.finish()
    }

    /// The editor can use the canvas around the picture. Only rebuild labels and
    /// buttons on a new result or DPI change, and reuse the buffers while panning.
    fn place_chips(&mut self) {
        let Some(origin) = self
            .scan
            .shared
            .origin
            .filter(|_| !self.text.qr().is_empty())
        else {
            self.scan.chips.clear();
            return;
        };
        let key = self.chips_key();
        if self.scan.chips_for == Some(key) {
            return;
        }
        self.scan.chips_for = Some(key);
        let view = self.words_view(origin);
        let picture = outer_px(self.on_screen(self.visible()));
        let canvas = self.canvas();
        let notice = self.toast_shown().map(|t| t.rest);
        let zoom = self.zoom_chip.as_ref().map(|t| t.rect);
        let hits = self.text.qr();
        let mut obstacles = std::mem::take(&mut self.scan.obstacles);
        obstacles.clear();
        obstacles.extend(
            hits.iter()
                .map(|hit| outer_px(self.on_screen(hit.rect.translate(origin.x, origin.y)))),
        );
        if let TextState::Ready { text, .. } = self.text.state() {
            obstacles.extend(
                text.lines
                    .iter()
                    .flat_map(|line| line.words.iter().map(|word| view.to_target(word.rect))),
            );
        }
        let hidden = self.hidden_rects();
        let scan = &mut self.scan;
        scan.obstacles = obstacles;
        let (codes, words) = scan.obstacles.split_at(hits.len());
        // The codes under a hiding object of the drawing get no chip: what the user hid
        // shows in none. Rebuilt when that changes ([`State::chips_key`]).
        let shown: Vec<bool> = hits.iter().map(|hit| !qr_hidden(hit, &hidden)).collect();
        let kept = |i: usize| shown.get(i).copied().unwrap_or(false);
        let changed = scan.chips.len() != shown.iter().filter(|s| **s).count()
            || scan
                .chips
                .first()
                .is_some_and(|chip| chip.scale_percent != self.scale)
            || scan.chips.iter().any(|c| !kept(chip_index(c)));
        if changed {
            scan.chips = (0..u8::MAX)
                .zip(hits)
                .filter(|(index, _)| kept(usize::from(*index)))
                .map(|(index, hit)| {
                    chip_of(hit, codes[usize::from(index)], canvas, self.scale, index)
                })
                .collect();
        }
        scan.shown_codes.clear();
        scan.shown_codes.extend(
            codes
                .iter()
                .enumerate()
                .filter(|(i, _)| kept(*i))
                .map(|(_, c)| *c),
        );
        let clear = Chip::place_in_editor(
            &mut scan.chips,
            &scan.shown_codes,
            picture,
            canvas,
            notice,
            zoom,
            words,
        );
        scan.chips_overflow = clear < scan.chips.len();
        if changed {
            scan.shared.chip_hover = None;
            if matches!(self.resting, Some(TipTarget::Chip(_))) {
                self.hide_tooltip();
            }
        }
        if let Some(id) = self.scan.chip_press {
            self.chip_look(id, ControlState::Pressed);
        }
    }

    /// The QR chips that show: in Scan text mode only, outside the crop tool.
    fn shown_chips(&self) -> &[Chip] {
        if self.chips_shown() {
            &self.scan.chips
        } else {
            &[]
        }
    }

    /// Whether the QR chips show ([`State::shown_chips`]).
    fn chips_shown(&self) -> bool {
        self.markup.scan_text_on() && self.crop.is_none()
    }

    /// Marks the copy buttons shown (the picker's value, the chips' Copy) with the check
    /// showing, if any; it ends once its time is over or its button has gone
    /// ([`CopiedCheck::mark`]).
    fn mark_copied(&mut self) {
        let now = Instant::now();
        let chips: &mut [Chip] = if self.chips_shown() {
            &mut self.scan.chips
        } else {
            &mut []
        };
        let bar = self
            .picker
            .iter_mut()
            .flat_map(|k| k.bar.controls.iter_mut());
        let copies = chips.iter_mut().map(|c| &mut c.copy);
        self.copied.mark(bar.chain(copies), now);
    }

    /// The QR chip under `p` (the last painted, on top, first), and its button there if
    /// any.
    fn chip_at(&self, p: Point) -> Option<(&Chip, Option<ControlId>)> {
        scan_state::chip_at(self.shown_chips(), p)
    }

    /// Shows QR chip button `id` in `state` (pressed, or at rest).
    fn chip_look(&mut self, id: ControlId, state: ControlState) {
        scan_state::chip_look(&mut self.scan.chips, id, state);
    }

    // ---------- Crop ----------

    fn start_crop(&mut self) {
        self.stop_frame_motion();
        // The words stay until the crop changes the picture ([`State::end_crop`]).
        self.markup.set_scan_text(false);
        let e = self.markup.choose_tool(Tool::Crop);
        self.auto.note(e);
        self.markup.set_row(self.scale, self.client.w as i32);
        // The whole picture glides into view round the crop, which stays where it showed;
        // its marks and the dim come in meanwhile.
        self.glide(|s| {
            s.crop = Some(s.markup.doc.crop().unwrap_or_else(|| s.full()));
            s.fit();
        });
        self.crop_motion.set(true, Instant::now());
    }

    /// Leaves the crop tool, applying the rectangle (`apply`, Enter or Apply: one undo
    /// step if it changed) or not (Esc or Cancel).
    fn end_crop(&mut self, apply: bool) {
        let now = Instant::now();
        let (from, origin) = (self.shown_view_at(now), self.visible());
        let Some(r) = self.crop.take() else { return };
        self.crop_drag = None;
        // Its marks and the dim fade out where the rectangle glides.
        self.crop_gone = Some(r);
        self.crop_motion.set(false, now);
        // Recognised before the crop, or still being recognised: dropped.
        self.drop_scan();
        if apply {
            let new = (r != self.full()).then_some(r);
            if self.markup.doc.set_crop(new) {
                self.auto.note(Effect::Changed);
            } else if new != self.markup.doc.crop() {
                self.show_toast(
                    ToastKind::Problem,
                    "This crop is too large with the current frame".into(),
                );
            }
        }
        let e = self.markup.choose_tool(Tool::Select);
        self.auto.note(e);
        self.markup.set_row(self.scale, self.client.w as i32);
        // The part kept glides to fill the window.
        self.fit();
        self.glide_from(from, origin, now);
    }

    // ---------- Colour picker ----------

    /// The colour picker becomes the tool: its bar (the overlay's) under the command row,
    /// with no colour yet, and the magnifier at the pointer over the picture
    /// ([`State::mouse_move`]). Back returns to the tool chosen before.
    fn open_picker(&mut self) {
        let back = self.markup.tools.tool();
        let e = self.markup.choose_tool(Tool::ColorPicker);
        self.auto.note(e);
        self.picked = [0; 4];
        // What was made ahead for its bar, if it still shows what lies under the bar now.
        let bar = self.new_picker_bar();
        let ready = self.picker_ready.take() == Some(self.picker_ready_key(&bar));
        if !ready && self.picker_leaving.is_none() {
            self.picker_scene = None;
        }
        self.picker_opened = Some((Instant::now(), ready));
        self.picker = Some(PickerBar {
            bar,
            focus: None,
            back,
            pressed: false,
            pressed_on: None,
            motion: self
                .picker_leaving
                .take()
                .unwrap_or_else(|| BarAnimations::new(self.animations)),
        });
        info!(?back, "editor: colour picker");
    }

    /// What decides what [`State::prepare_picker`] makes for `bar`: where it is, what lies
    /// under it (the canvas, the drawing, Scan text's highlights and chips), the theme and
    /// the acrylic.
    fn picker_ready_key(&self, bar: &Bar) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        let area = self.picker_scene_area_of(bar);
        (bar.rect, bar.menu.rect, area).hash(&mut h);
        area.map(|a| self.canvas_key(a)).hash(&mut h);
        self.markup.revision().hash(&mut h);
        (
            self.shown_words().map(|_| self.scan.shared.revision),
            self.chips_print().map(|c| c.hash),
        )
            .hash(&mut h);
        (self.acrylic, self.dark, self.accent, self.built_on).hash(&mut h);
        h.finish()
    }

    /// The pointer came to the colour picker's button: what its bar's first frame needs is
    /// made now, before the click, so that frame only paints (as the overlay makes its
    /// picker's bar when it opens): the picture of the canvas under the bar and its format
    /// menu (their acrylic), their blurred backdrops and shadows, and the layer the bar's
    /// entrance fades in. Made once while it holds ([`State::picker_ready_key`]); nothing
    /// while the picker is open or its bar still fades out (it has all that already).
    fn prepare_picker(&mut self) {
        if self.picker.is_some() || self.picker_leaving.is_some() {
            return;
        }
        let client = Rect {
            left: 0,
            top: 0,
            right: self.client.w as i32,
            bottom: self.client.h as i32,
        };
        // As it opens: no colour yet.
        let mut bar = editor_picker_bar(
            client,
            self.scale,
            [0; 4],
            self.picker_format,
            self.picker_copy_on_click,
        );
        let key = self.picker_ready_key(&bar);
        if self.picker_ready == Some(key) {
            return;
        }
        let started = Instant::now();
        self.picker_scene = None;
        if self.acrylic
            && let Some(area) = self.picker_scene_area_of(&bar)
        {
            self.paint_picker_scene(area);
        }
        let scene = self
            .picker_scene
            .as_ref()
            .map(|s| (s.target.as_image(), s.origin));
        let Some(target) = self.target.as_mut() else {
            return;
        };
        let nowhere = RectF {
            left: 0.0,
            top: 0.0,
            right: 0.0,
            bottom: 0.0,
        };
        let (dark, accent) = (self.dark, self.accent);
        let backdrop = &self.picker_backdrop;
        let behind = || {
            scene.as_ref().map(|(image, origin)| Behind {
                image,
                origin: *origin,
            })
        };
        let reach = dip_to_px(SHADOW_REACH_DIP, self.scale);
        let place = RectF::from(grow(bar.rect, reach));
        let prepared = target.begin().and_then(|mut p| {
            // Its entrance fades in a layer: one at its place, fully transparent, so
            // Direct2D has the layer's surface before the first frame needs it. Nothing
            // shows.
            p.clip(place, |p| {
                p.opacity(0.0, |p| {
                    let settled = Motion::SETTLED;
                    paint_bar_with(p, &bar, dark, accent, None, &settled, backdrop, behind());
                });
            });
            // Clipped to nothing: the backdrops and shadows are made, nothing is drawn. The
            // bar's, then with its format menu open.
            bar.menu.open = true;
            p.clip(nowhere, |p| {
                let settled = Motion::SETTLED;
                paint_bar_with(p, &bar, dark, accent, None, &settled, backdrop, behind());
            });
            p.finish()
        });
        if let Err(e) = prepared {
            warn!("editor: cannot prepare the colour picker's bar: {e}");
            return;
        }
        self.picker_ready = Some(key);
        debug!(
            us = started.elapsed().as_micros() as u64,
            acrylic = self.picker_scene.is_some(),
            "editor: colour picker's bar made ahead"
        );
    }

    /// The picker's bar for the window's size and the colour, format and toggle now.
    fn new_picker_bar(&self) -> Bar {
        let client = Rect {
            left: 0,
            top: 0,
            right: self.client.w as i32,
            bottom: self.client.h as i32,
        };
        editor_picker_bar(
            client,
            self.scale,
            self.picked,
            self.picker_format,
            self.picker_copy_on_click,
        )
    }

    /// Makes the picker's bar again (the colour, the format or the toggle changed, or the
    /// window), keeping its buttons' looks; its menu closes.
    fn picker_bar_again(&mut self) {
        let fresh = self.new_picker_bar();
        let (color, format, on) = (self.picked, self.picker_format, self.picker_copy_on_click);
        if let Some(k) = &mut self.picker {
            k.bar = bar_again(&k.bar, fresh, color, format, on);
        }
        self.show_live();
    }

    /// With no colour picked, the bar shows the one under the pointer, live: the
    /// magnifier's middle pixel, as a click would pick it (in place, no new bar).
    fn show_live(&mut self) {
        if self.picked[3] != 0 {
            return;
        }
        let Some((_, cells)) = &self.magnifier else {
            return;
        };
        let mid = MAGNIFIER_CELLS / 2;
        let Some(c) = cells.pixel(mid, mid).filter(|c| c[3] > 0) else {
            return;
        };
        if let Some(k) = &mut self.picker {
            show_colour(&mut k.bar, [c[0], c[1], c[2], 0xff]);
        }
    }

    fn hide_magnifier(&mut self) {
        if let Some(old) = self.magnifier.take() {
            self.magnifier_fade.leave(old, self.frame_now());
        }
    }

    /// Picking ends: the tool `to`, no bar, no magnifier.
    fn leave_picker(&mut self, to: Tool) {
        let e = self.markup.choose_tool(to);
        self.auto.note(e);
        self.picker_goes();
        self.hide_magnifier();
        self.copied.clear();
    }

    /// The picker is no longer the tool (another was chosen, the crop started): its bar
    /// goes.
    fn sync_picker(&mut self) {
        if self.picker.is_some() && self.markup.tools.tool() != Tool::ColorPicker {
            self.picker_goes();
            self.hide_magnifier();
            self.copied.clear();
        }
    }

    /// The picker's bar goes, gone for input at once: it fades out and slides up over its
    /// acrylic, kept until it has ([`State::paint_now`]).
    fn picker_goes(&mut self) {
        if matches!(self.text_feedback, Some(CopyConfirmation::Colour { .. })) {
            self.text_feedback = None;
        }
        let Some(mut k) = self.picker.take() else {
            return;
        };
        let now = self.frame_now();
        k.motion.update(&k.bar, None, now);
        k.motion.leave(now);
        if k.motion.bar_ghost(now).is_some() {
            if let Some(area) = self.picker_ghost_area(&k.motion, now) {
                self.parts.push(area);
            }
            self.picker_leaving = Some(k.motion);
        } else {
            self.picker_scene = None;
        }
    }

    /// Where the picker's bar that went still paints at `now`, its shadow and slide with it.
    fn picker_ghost_area(&self, motion: &BarAnimations, now: Instant) -> Option<Rect> {
        let (bar, _) = motion.bar_ghost(now)?;
        Some(grow(bar.rect, self.px(SHADOW_REACH_DIP)))
    }

    /// Virtual-key `vk` for the picker's bar, as the overlay's takes it ([`bar_key`]),
    /// while no flyout is open; false when it is not the bar's.
    fn picker_key(&mut self, vk: u16, shift: bool, alt: bool) -> bool {
        if self.markup.flyout.is_some() {
            return false;
        }
        let Some(k) = &mut self.picker else {
            return false;
        };
        match bar_key(&mut k.bar, &mut k.focus, vk, shift, alt) {
            BarKey::NotMine => return false,
            BarKey::Used => {}
            BarKey::Activate(id) => self.picker_act(id),
            BarKey::Back => self.picker_act(ControlId::Back),
            BarKey::Pick => {
                if let Some(p) = self.pointer() {
                    self.pick(p);
                }
            }
        }
        true
    }

    /// Where the pointer is in the window, if it is over the picture.
    fn pointer(&self) -> Option<Point> {
        let mut pt = POINT::default();
        // SAFETY: `pt` is a live local; our window.
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt).ok()?;
            let _ = ScreenToClient(self.hwnd, &mut pt);
        }
        let p = Point { x: pt.x, y: pt.y };
        (self.on_picture(p) && !self.over_controls(p)).then_some(p)
    }

    /// A button or menu item of the picker's bar acts. The overlay's meanings, as far as an
    /// editor allows: Back (and Esc) returns to the tool chosen before the picker, Close
    /// leaves picking for the Select tool (the editor stays open); the value copies the
    /// colour, the format menu sets how the bar shows it, the toggle turns "Copy on click"
    /// over in every window.
    fn picker_act(&mut self, id: ControlId) {
        match id {
            ControlId::Back => {
                let back = self.picker.as_ref().map_or(Tool::Select, |k| k.back);
                self.leave_picker(back);
            }
            ControlId::Close => self.leave_picker(Tool::Select),
            ControlId::FormatHex | ControlId::FormatRgb => {
                if let Some(format) = ColorFormat::of(id) {
                    self.picker_format = format;
                    // As in the overlay: the format chosen is the one `last` copies.
                    self.picker_last_copied = format;
                }
                self.picker_bar_again();
            }
            ControlId::HexValue | ControlId::RgbValue => {
                // Copied by hand: "Copy on click" set to `last` copies in this format.
                self.picker_last_copied = self.picker_format;
                self.copy_colour(self.picker_format);
            }
            ControlId::CopyOnClick => {
                self.picker_copy_on_click = !self.picker_copy_on_click;
                self.picker_bar_again();
                self.requests
                    .push(EditorRequest::PickerCopyOnClick(self.picker_copy_on_click));
            }
            _ => {}
        }
    }

    /// A click (or Enter) at `p` on the picture while picking: the colour there shows on
    /// the bar; with "Copy on click" it also goes to the clipboard at once, and the bar
    /// confirms it in place, as on the overlay. A new colour not copied ends a check
    /// showing: the bar no longer shows what was copied.
    fn pick(&mut self, p: Point) {
        let at = self.picture_at(p);
        let px = Point {
            x: at.x.floor() as i32,
            y: at.y.floor() as i32,
        };
        if !self.visible().contains(px) {
            return;
        }
        let (pixels, origin) = self.painted(px);
        let (x, y) = (
            at.x.floor() - origin.x as f32,
            at.y.floor() - origin.y as f32,
        );
        if x < 0.0 || y < 0.0 {
            return;
        }
        let Some(c) = pixels.pixel(x as u32, y as u32) else {
            return;
        };
        let colour = picker_colour(c);
        if colour != self.picked {
            self.copied.clear();
        }
        self.picked = colour;
        self.picker_bar_again();
        if self.picker_copy_on_click {
            self.copy_colour(copy_format(
                self.picker_copy_format,
                self.picker_last_copied,
            ));
        }
    }

    /// Copies the colour picked in `format` (the tests' stand-in, never the clipboard, in
    /// tests); the bar shows it, so it confirms it in place: the value's copy button shows
    /// the check, as on the overlay ([`State::confirm_copy`]).
    fn copy_colour(&mut self, format: ColorFormat) {
        if self.picked[3] == 0 {
            return;
        }
        let text = format.text(self.picked);
        self.ask_text_copy(
            &text,
            CopyConfirmation::Colour {
                button: self.picker_format.value_id(),
                colour: self.picked,
            },
        );
    }

    /// Copy button `id` copied what its bar shows: it confirms it with the check for 1.5 s
    /// instead of a toast ([`CopiedCheck`]); a new copy starts it again.
    fn confirm_copy(&mut self, id: ControlId) {
        self.copied.copied(id, Instant::now());
        self.arm_check_timer();
    }

    /// Sets [`CHECK_TIMER`] for when the check showing goes back to Copy's glyph (the next
    /// schedule then paints it), or stops it with none.
    fn arm_check_timer(&mut self) {
        let now = Instant::now();
        self.copied.expire(now);
        match self.copied.ends() {
            Some(end) => {
                let ms = u32::try_from(end.saturating_duration_since(now).as_millis())
                    .unwrap_or(u32::MAX)
                    .max(1);
                // SAFETY: our window and timer; setting it again replaces it.
                unsafe { SetTimer(Some(self.hwnd), CHECK_TIMER, ms, None) };
            }
            None => {
                // SAFETY: our window and timer.
                let _ = unsafe { KillTimer(Some(self.hwnd), CHECK_TIMER) };
            }
        }
    }

    /// Whether `p` is on the command row, the open flyout, or the picker's bar or its open
    /// menu.
    fn over_controls(&self, p: Point) -> bool {
        self.markup.over_controls(p) || self.picker.as_ref().is_some_and(|k| over_bar(&k.bar, p))
    }

    /// Cache a small native patch around the loupe. Its outer five cells
    /// provide room to move without a read-back. Never sample past the crop.
    fn painted(&mut self, at: Point) -> (Arc<Bitmap>, Point) {
        let doc = &self.markup.doc;
        if !doc.paints_foreground() && doc.crop().is_none() {
            return (Arc::clone(&self.picture), Point::default());
        }
        let key = PaintedKey {
            revision: doc.revision(),
            crop: doc.crop(),
        };
        let crop = key.crop.unwrap_or_else(|| self.full());
        let around = |half: i32| {
            Rect {
                left: at.x - half,
                top: at.y - half,
                right: at.x + half + 1,
                bottom: at.y + half + 1,
            }
            .intersect(&crop)
        };
        if let Some((k, b, o)) = &self.painted
            && *k == key
        {
            let held = Rect {
                left: o.x,
                top: o.y,
                right: o.x + b.size.w as i32,
                bottom: o.y + b.size.h as i32,
            };
            if b.size.w == 0
                || around((snip_render::MAGNIFIER_CELLS / 2) as i32)
                    .is_some_and(|r| held.intersect(&r) == Some(r))
            {
                return (Arc::clone(b), *o);
            }
        }
        let Some(area) = around(63) else {
            return (Arc::new(Bitmap::new(Size::default())), Point::default());
        };
        let pixels = if doc.paints_foreground() {
            self.image.as_ref().and_then(|image| {
                snip_render::sample_picture(&self.renderer, image, doc, crop, area)
            })
        } else {
            self.picture.crop(area)
        };
        let origin = Point {
            x: area.left,
            y: area.top,
        };
        #[cfg(test)]
        let pixels = pixels.filter(|_| !self.fail_flatten);
        let b = Arc::new(pixels.unwrap_or_else(|| {
            self.show_toast(ToastKind::Problem, PICKING_FAILED.into());
            Bitmap::new(Size::default())
        }));
        self.painted = Some((key, Arc::clone(&b), origin));
        (b, origin)
    }

    // ---------- Clipboard and files ----------

    /// Two requests for the same edit can share the one read-back, even
    /// while one is being written to a file and the other to the clipboard.
    fn output_pixels(&mut self) -> Option<Arc<Bitmap>> {
        if self.markup.doc.frame().is_some() {
            return self.frame_input(RowRead::Wait, None)?.bitmap();
        }
        let revision = self.markup.doc.revision();
        #[cfg(test)]
        if self.fail_flatten {
            return self.flattened();
        }
        if self.image.is_some()
            && !self.needs_recovery()
            && let Some(b) = self.shared_output.get(revision)
        {
            return Some(b);
        }
        let b = self.flattened()?;
        if !Arc::ptr_eq(&b, &self.picture) {
            self.shared_output.remember(revision, &b);
        }
        Some(b)
    }

    /// The picture with its drawing, cut to the crop.
    fn flattened(&self) -> Option<Arc<Bitmap>> {
        let image = self.image.as_ref()?;
        let out = Region::Rect(self.markup.doc.crop().unwrap_or_else(|| self.full()));
        let started = Instant::now();
        #[cfg(test)]
        if self.fail_flatten {
            warn!("editor: cannot flatten the picture: failed for the test");
            return None;
        }
        if uses_original_pixels(&self.markup.doc) {
            return Some(Arc::clone(&self.picture));
        }
        match flatten_image(
            &self.renderer,
            &self.picture,
            image,
            &self.markup.doc,
            Point { x: 0, y: 0 },
            &out,
        ) {
            Ok(b) => {
                info!(
                    ms = started.elapsed().as_secs_f64() * 1000.0,
                    "editor: flattened"
                );
                Some(Arc::new(b))
            }
            Err(e) => {
                warn!("editor: cannot flatten the picture: {e}");
                None
            }
        }
    }

    fn cancel_pending_picture(&mut self) {
        self.saved_copy = None;
        drop(self.take_auto_copy());
    }

    /// Stop the hold and read-back timers. A manual picture can still use
    /// the work. Leave a submitted copy in flight until its answer arrives.
    fn take_auto_copy(&mut self) -> Option<(u64, Flattening)> {
        if self.auto.wanted() {
            self.auto.copied_by_hand();
        }
        let held = self.cancel_held_copy();
        let pending = self.take_copy_back();
        if pending.is_some() || held {
            self.auto.not_copied();
        }
        pending
    }

    fn transfer_name(&self) -> Option<Arc<str>> {
        match &self.file {
            Some(path) => crate::sharing::leaf(path),
            None => self.imported_name.clone(),
        }
    }

    /// Both manual commands commit the same flattened crop. Cancel a pending
    /// automatic copy before taking the ticket, even if flattening takes time.
    fn copy_by_hand(&mut self, as_file: bool) {
        self.forget_text_reply();
        self.drop_scan();
        // An ordinary copy can go out before the button repaints at the end
        // of this message. Recover first if the device or image was lost.
        if as_file
            || self.image.is_none()
            || !uses_original_pixels(&self.markup.doc)
            || self.needs_recovery()
        {
            self.schedule();
        }
        let pending = self.take_auto_copy();
        let ticket = ClipTicket::now();
        let message = if as_file {
            snip_render::TOAST_TEXT_PNG_FILE
        } else {
            "Copied to clipboard"
        };
        self.picture_notice = Some((ticket, message));
        if as_file {
            if let Some(input) = self.copy_input(pending) {
                self.auto.copied_by_hand();
                if let Some(copies) = &self.png_copies {
                    copies.request(self.transfer_name(), ticket, self.copy_reply(Some(ticket)))(
                        input,
                    );
                    return;
                }
            }
        } else if let Some(picture) = self.clipboard_picture(pending) {
            self.auto.copied_by_hand();
            self.submit_picture(picture, Some(ticket));
            return;
        }
        warn!("editor: nothing copied: the picture could not be prepared");
        self.show_toast(ToastKind::Problem, COPY_FAILED.into());
    }

    fn submit_picture(&mut self, picture: row_copy::Source, manual: Option<ClipTicket>) {
        let ticket = manual.unwrap_or(self.auto_ticket);
        let done = self.copy_reply(manual);
        let copy = self.copy_image;
        self.row_copies
            .submit(picture, move |pixels| copy(pixels, ticket, done));
    }

    /// Choose which pixels the owner can read directly and which crops
    /// to assemble first so a tiny cutout need not keep its source.
    fn clipboard_picture(
        &mut self,
        pending: Option<(u64, Flattening)>,
    ) -> Option<row_copy::Source> {
        let input = self.copy_input(pending)?;
        self.source_for_copy(input)
    }

    fn source_for_copy(&mut self, input: SaveInput) -> Option<row_copy::Source> {
        match input {
            SaveInput::Framed(output) => Some(row_copy::Source::Framed(output)),
            SaveInput::Ready(pixels) => Some(row_copy::Source::Ready(pixels)),
            SaveInput::Rows(rows) => {
                // A device recovery can reset the weak copy cache during the hold.
                let revision = self.markup.doc.revision();
                if self.shared_output.revision != revision {
                    self.shared_output.remember_rows(revision, &rows);
                }
                self.shared_output
                    .building
                    .prepare(rows)
                    .or_else(|| self.output_pixels().map(row_copy::Source::Ready))
            }
        }
    }

    /// An untouched picture is ready to copy. For edits, prefer saved pixels
    /// or a pending read-back, then keep new crops or marks as rows.
    fn copy_input(&mut self, pending: Option<(u64, Flattening)>) -> Option<SaveInput> {
        let saved = self.take_saved_copy();
        if self.markup.doc.frame().is_some() {
            return saved.or_else(|| self.frame_input(RowRead::Wait, None));
        }
        #[cfg(test)]
        if self.fail_flatten {
            return self.output_pixels().map(SaveInput::Ready);
        }
        self.image.as_ref()?;
        if uses_original_pixels(&self.markup.doc) {
            return Some(SaveInput::Ready(Arc::clone(&self.picture)));
        }
        if !self.needs_recovery() {
            if saved.is_some() {
                return saved;
            }
            let drawing = self.markup.doc.revision();
            if let Some(input) = self.shared_output.for_save(drawing) {
                return Some(input);
            }
            if let Some(mut pending) = pending {
                match self.shared_output.finish_read_back(drawing, &mut pending) {
                    Ok(Some(pixels)) => return Some(SaveInput::Ready(pixels)),
                    Ok(None) => {}
                    Err(e) => warn!("editor: cannot reuse the automatic read-back: {e}"),
                }
            }
            if let Some(rows) = self.painted_rows(drawing, RowRead::Wait) {
                return Some(SaveInput::Rows(rows));
            }
        }
        self.output_pixels().map(SaveInput::Ready)
    }

    fn arm_timer(&self, id: usize, wait: Duration) -> bool {
        #[cfg(test)]
        if self.fail_timer == Some(id) {
            return false;
        }
        let ms = u32::try_from(wait.as_nanos().div_ceil(1_000_000)).unwrap_or(u32::MAX);
        // SAFETY: our window and timer, on its thread.
        unsafe { SetTimer(Some(self.hwnd), id, ms, None) != 0 }
    }

    /// A message already in the queue survives cancelling or restarting its timer.
    /// On an early wake, wait out the rest of the newest hold if Windows lets us.
    fn timer_due(&self, id: usize, until: Instant) -> bool {
        let remaining = until.saturating_duration_since(self.frame_now());
        remaining.is_zero() || !self.arm_timer(id, remaining)
    }

    /// An automatic copy is due: held for [`State::copy_hold`] after this step (a newer step
    /// restarts the wait), or at once when the hold is zero. A copy still on the graphics
    /// card is dropped meanwhile: the held one has a newer picture.
    fn auto_copy_soon(&mut self) {
        if self.copy_hold.is_zero() {
            self.start_auto_copy();
            return;
        }
        self.drop_copy_back();
        self.copy_due = true;
        self.copy_after = self.frame_now() + self.copy_hold;
        if !self.arm_timer(AUTO_COPY_TIMER, self.copy_hold) {
            // No timer: the copy goes now rather than never.
            self.fire_held_copy(true);
        }
    }

    /// The held automatic copy goes, if one is held: at its timer, or at once (`now`) as
    /// the editor loses the activation. While a press is under way (a stroke, a slider) it
    /// waits on: its timer looks again, and the press's own step restarts the wait.
    fn fire_held_copy(&mut self, now: bool) {
        if !self.copy_due || (!now && !self.timer_due(AUTO_COPY_TIMER, self.copy_after)) {
            return;
        }
        if self.markup.pressed() || self.crop_drag.is_some() {
            if !now && self.arm_timer(AUTO_COPY_TIMER, self.copy_hold) {
                self.copy_after = self.frame_now() + self.copy_hold;
            }
            return;
        }
        self.cancel_held_copy();
        if !self.auto_copy {
            self.auto.not_copied();
            return;
        }
        self.auto.held_copy_starts();
        self.start_auto_copy();
    }

    /// Drops the held automatic copy and its timer; whether one was held.
    fn cancel_held_copy(&mut self) -> bool {
        if !std::mem::take(&mut self.copy_due) {
            return false;
        }
        // SAFETY: our window and timer; a timer already gone only makes the call fail.
        let _ = unsafe { KillTimer(Some(self.hwnd), AUTO_COPY_TIMER) };
        true
    }

    fn take_saved_copy(&mut self) -> Option<SaveInput> {
        let (revision, input) = self.saved_copy.take()?;
        if self.markup.doc.frame().is_some() && matches!(input, SaveInput::Rows(_)) {
            return None;
        }
        (revision == self.markup.doc.revision()).then_some(input)
    }

    /// Use a saved edit, crop or small black boxes without waiting for
    /// drawing. Other automatic copies still take the asynchronous path.
    fn held_picture(&mut self) -> Option<row_copy::Source> {
        if let Some(input) = self.take_saved_copy() {
            return self.source_for_copy(input);
        }
        #[cfg(test)]
        if self.fail_flatten {
            return None;
        }
        if self.markup.doc.frame().is_some() {
            return self.frame_source(RowRead::Ready, None);
        }
        if uses_original_pixels(&self.markup.doc) || self.image.is_none() || self.needs_recovery() {
            return None;
        }
        let drawing = self.markup.doc.revision();
        let input = self.shared_output.for_save(drawing).or_else(|| {
            self.painted_rows(drawing, RowRead::Ready)
                .map(SaveInput::Rows)
        })?;
        self.source_for_copy(input)
    }

    /// Both hiding for Save and closing can be the last turn of this window.
    /// Hand off the final edit now, with its own ticket, before losing the window.
    fn flush_closing_copy(&mut self) {
        if !(self.cancel_held_copy() || self.auto.wanted()) || !self.auto_copy {
            return;
        }
        self.auto.held_copy_starts();
        match self.held_picture().or_else(|| {
            if self.markup.doc.frame().is_some() {
                self.frame_source(RowRead::Wait, None)
            } else {
                self.output_pixels().map(row_copy::Source::Ready)
            }
        }) {
            Some(picture) => self.submit_picture(picture, None),
            None => {
                self.auto.not_copied();
                warn!("editor: the last edits not copied: the picture could not be flattened");
            }
        }
    }

    /// For an automatic copy needing paint, read the drawing back from the graphics
    /// card without waiting for it ([`State::poll_copy`]), through a staging texture made
    /// for it and dropped once its pixels are delivered (a 4K one holds ~33 MB). A copy
    /// still on its way is replaced, in its texture: it never comes.
    fn start_auto_copy(&mut self) {
        // The frame first: the edit shows before the copy takes the thread.
        self.schedule();
        if let Some(picture) = self.held_picture() {
            self.drop_copy_back();
            self.submit_picture(picture, None);
            return;
        }
        let original = self.image.is_some() && uses_original_pixels(&self.markup.doc);
        #[cfg(test)]
        let original = original && !self.fail_flatten;
        if original {
            // Undo can remove the last edit while its read-back is still pending.
            self.drop_copy_back();
            self.send_auto_copy(Arc::clone(&self.picture));
            return;
        }
        let keep = self.copy_back.take().and_then(|(_, f)| f.into_kept());
        let started = Instant::now();
        let made = self.image.as_ref().map(|image| {
            start_flatten_image(
                &self.renderer,
                &self.picture,
                image,
                &self.markup.doc,
                Point { x: 0, y: 0 },
                &Region::Rect(self.markup.doc.crop().unwrap_or_else(|| self.full())),
                keep,
            )
        });
        #[cfg(test)]
        let made = match made {
            Some(_) if self.fail_flatten => Some(Err(WinError::new(
                "editor: failed for the test",
                windows::Win32::Foundation::E_FAIL.0,
            ))),
            made => made,
        };
        match made {
            Some(Ok(mut f)) => {
                // A large picture is copied out on the copy thread; this window looks again
                // the moment it is done, not at the timer's next tick.
                let hwnd = self.hwnd.0 as isize;
                f.wake_with(Arc::new(move || {
                    // SAFETY: posting to a window handle is safe from any thread; a window
                    // gone meanwhile only makes the call fail.
                    let _ = unsafe {
                        PostMessageW(
                            Some(HWND(hwnd as *mut core::ffi::c_void)),
                            WM_EDITOR_WAKE,
                            WPARAM(0),
                            LPARAM(0),
                        )
                    };
                }));
                info!(
                    ms = started.elapsed().as_secs_f64() * 1000.0,
                    ready = f.is_ready(),
                    "editor: auto-copy flattening started"
                );
                let ready = f.is_ready();
                self.copy_back = Some((self.markup.doc.revision(), f));
                if ready {
                    // Made on the processor (no drawing): it goes at once.
                    self.poll_copy();
                } else {
                    // SAFETY: our window, on its thread; the timer ends at the picture.
                    unsafe { SetTimer(Some(self.hwnd), COPY_TIMER, USER_TIMER_MINIMUM, None) };
                }
            }
            Some(Err(e)) => {
                warn!("editor: cannot flatten the picture: {e}");
                self.auto.not_copied();
                self.show_toast(ToastKind::Problem, SOMETHING_WENT_WRONG.into());
            }
            // Nothing reaches the clipboard thread, so nothing will answer: the automatic
            // copy must not wait for it.
            None => self.auto.not_copied(),
        }
    }

    /// Takes the automatic copy's picture once the graphics card has copied it back, never
    /// waiting, and hands it to the clipboard's thread.
    fn poll_copy(&mut self) {
        #[cfg(test)]
        if self.hold_read_back {
            return;
        }
        let Some((revision, f)) = &mut self.copy_back else {
            return;
        };
        let started = Instant::now();
        let taken = f.poll();
        let b = match taken {
            Ok(None) => return,
            Ok(Some(b)) => b,
            Err(e) => {
                warn!("editor: cannot read the flattened picture back: {e}");
                self.drop_copy_back();
                self.auto.not_copied();
                self.show_toast(ToastKind::Problem, SOMETHING_WENT_WRONG.into());
                return;
            }
        };
        info!(
            ms = started.elapsed().as_secs_f64() * 1000.0,
            "editor: auto-copy read back"
        );
        let b = Arc::new(b);
        // The staging texture is always just the finished source crop. A
        // new frame or an undo while it was pending invalidates the reply.
        if (self.framing.is_some() || self.spot.is_some())
            && self.markup.doc.revision() != *revision
        {
            self.drop_copy_back();
            self.auto.not_copied();
            return;
        }
        if self.markup.doc.frame().is_some() {
            self.drop_copy_back();
            if let Some(output) = self.frame_source(RowRead::Wait, Some(b)) {
                self.submit_picture(output, None);
            } else {
                self.auto.not_copied();
                self.show_toast(ToastKind::Problem, COPY_FAILED.into());
            }
            return;
        }
        self.shared_output.remember(*revision, &b);
        self.drop_copy_back();
        self.send_auto_copy(b);
    }

    /// Take the automatic read-back and stop polling it.
    fn take_copy_back(&mut self) -> Option<(u64, Flattening)> {
        let pending = self.copy_back.take()?;
        // SAFETY: our window and timer; a timer already gone only makes the call fail.
        let _ = unsafe { KillTimer(Some(self.hwnd), COPY_TIMER) };
        Some(pending)
    }

    fn drop_copy_back(&mut self) -> bool {
        self.take_copy_back().is_some()
    }

    /// Deliver this edit with the ticket from when it was made. An automatic
    /// reply releases the next copy without showing a manual confirmation.
    fn send_auto_copy(&self, b: Arc<Bitmap>) {
        (self.copy_image)(SaveInput::Ready(b), self.auto_ticket, self.copy_reply(None));
    }

    fn copy_reply(&self, manual: Option<ClipTicket>) -> crate::app::CopyDone {
        let answers = Arc::clone(&self.answers);
        let hwnd = self.hwnd.0 as isize;
        Box::new(move |result| {
            if let Err(e) = &result {
                warn!("editor: copy failed: {e}");
            }
            answers
                .list
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((manual, CopyEnd::from(&result)));
            answers.wake(hwnd);
        })
    }

    /// Where this window's recognition results go: from the recognition thread into
    /// [`Answers::texts`], then `WM_EDITOR_WAKE`, as the clipboard's answers come.
    fn text_sink(&self) -> TextSink {
        let answers = Arc::clone(&self.answers);
        let hwnd = self.hwnd.0 as isize;
        TextSink::new(move |done| {
            answers
                .texts
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(done);
            answers.wake(hwnd);
        })
    }

    /// Takes the clipboard's answers: a copy by hand asks for the toast ("Copied to
    /// clipboard", or [`COPY_FAILED`] when it failed; nothing when something newer was copied
    /// meanwhile, which stays); an automatic one lets the newest
    /// wanted copy go. Finished recognitions go to the text state, which keeps only the one
    /// still running.
    fn read_answers(&mut self, force: bool) -> bool {
        if !force && !self.answers.pending.swap(false, Ordering::AcqRel) {
            return true;
        }
        if force {
            self.answers.pending.store(false, Ordering::Release);
        }
        self.row_copies.reap();
        self.frame_answers();
        self.poll_text_copy();
        let texts: Vec<Done> = std::mem::take(
            &mut *self
                .answers
                .texts
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        for done in texts {
            self.text_done(done);
        }
        let all = self.read_saves();
        if self.closing && (!all || self.saves_out == 0) {
            self.finish_closing(all);
            if self.closed {
                return all;
            }
        }
        let answers = std::mem::take(
            &mut *self
                .answers
                .list
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        for (manual, copied) in answers {
            if let Some(ticket) = manual {
                match copied {
                    CopyEnd::Copied => {
                        if let Some((latest, message)) = self.picture_notice
                            && ticket == latest
                        {
                            self.show_toast(ToastKind::Done, message.into());
                        }
                    }
                    CopyEnd::Newer => {}
                    CopyEnd::Failed => self.show_toast(ToastKind::Problem, COPY_FAILED.into()),
                }
            } else if self.auto.answered() {
                if self.auto_copy {
                    self.auto_copy_soon();
                } else {
                    // Turned off meanwhile: the wanted copy never goes.
                    self.auto.not_copied();
                }
            }
        }
        all
    }

    /// Takes the background saves' answers; false when one of them failed.
    fn read_saves(&mut self) -> bool {
        let saves = std::mem::take(
            &mut *self
                .answers
                .saves
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        // A newer export may have failed before it could start its writer.
        let newer_failed = self.failed_save && self.saving_to.is_none();
        self.saves_out = self.saves_out.saturating_sub(saves.len());
        if self.saves_out == 0 {
            self.saving_to = None;
        }
        let mut all = true;
        for (revision, outcome, finished) in saves {
            all &= self.saved(revision, outcome, finished, newer_failed);
        }
        all
    }

    fn join_save(&mut self) {
        if let Some(running) = self.save_running.take() {
            #[cfg(test)]
            if let Some(release) = self.release_at_join.take() {
                assert!(release.send(()).is_ok(), "the save was no longer waiting");
            }
            let _ = running.join();
        }
    }

    /// Waits for the background saves still running and takes their answers; false when one
    /// of them failed.
    fn finish_saves(&mut self) -> bool {
        self.join_save();
        let all = self.read_saves();
        // None runs any more, also when one ended without an answer.
        if self.saves_out != 0 {
            self.markup.doc.mark_saved_revision(None);
        }
        (self.saving_to, self.saves_out) = (None, 0);
        all
    }

    /// "Save as" (: Ctrl+S): the dialog opens in the file's folder with its name, or
    /// with a new screenshot name. True when the picture was saved.
    fn save_as(&mut self, how: Saving) -> bool {
        #[cfg(test)]
        if let Some(path) = self.test_save_path.take() {
            return self.save_with(Replacement::checked(path), ImageFormat::Png, how);
        }
        #[cfg(test)]
        if let Some(asked) = &mut self.test_picker_cancelled {
            *asked = true;
            return false;
        }
        self.end_press();
        let folder = self
            .file
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf);
        let suggested = self
            .file
            .as_deref()
            .and_then(Path::file_name)
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| {
                snip_output::file_name(Kind::Screenshot, crate::app::local_now(), "png")
            });
        let suggested = if self.markup.doc.frame().is_some() && !self.file_framed {
            let stem = Path::new(&suggested)
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy();
            format!("{stem} - framed.png")
        } else {
            suggested
        };
        let Some((path, format)) =
            snip_output::save_as_dialog_in(self.hwnd.0 as isize, &suggested, folder.as_deref())
        else {
            return false;
        };
        self.save_with(Replacement::checked(path), format, how)
    }

    /// Where Save (or Save in the close question) writes without opening Save as: always
    /// the newest in-flight Save as or the editor's current file, never an older one, and
    /// never letting a framed picture silently replace an unframed file.
    fn save_destination(&self, how: Saving) -> Option<&Path> {
        // After a failed Save as, accepting the close question must never
        // redirect the failed write to the original file.
        if self.failed_save && how == Saving::Wait {
            return None;
        }
        let (path, framed) = if self.saves_out > 0 {
            // A newer request may have failed before an older writer finished.
            let (request, revision) = self.saving_to.as_ref()?;
            (request.path(), revision.framed)
        } else {
            (self.file.as_deref()?, self.file_framed)
        };
        if self.markup.doc.frame().is_some() && !framed {
            return None;
        }
        Some(path)
    }

    /// "Save" in More: over the open file, or the one a Save as is still writing (its save
    /// goes first, so nothing waits, and the file open before stays as it is should that one
    /// fail). Without an eligible one, Save as.
    fn save_over_file(&mut self, how: Saving) -> bool {
        let Some(path) = self.save_destination(how) else {
            return self.save_as(how);
        };
        let format = snip_output::format_of(path).unwrap_or(ImageFormat::Png);
        // Follow the pending request so a late arrival at a new name stays safe.
        let request = match &self.saving_to {
            Some((running, _)) => running.follow(),
            None => Replacement::new(path.to_owned()),
        };
        self.save_with(request, format, how)
    }

    /// Save and the close question both write the same immutable rows.
    /// The caller decides whether to wait for the file.
    fn save_input(&mut self, drawing: u64, original: bool) -> Option<SaveInput> {
        if self.markup.doc.frame().is_some() {
            return self.frame_input(RowRead::Wait, None);
        }
        #[cfg(test)]
        if self.fail_flatten {
            return self.save_pixels(drawing).map(SaveInput::Ready);
        }
        // An automatic read already started can supply this save. While
        // its timer is still running the save can supply the copy instead.
        let reading = self.auto_copy && self.copy_back.is_some();
        if !reading && !original && self.image.is_some() && !self.needs_recovery() {
            if let Some(saved) = self.shared_output.for_save(drawing) {
                return Some(saved);
            }
            if let Some(rows) = self.painted_rows(drawing, RowRead::Wait) {
                return Some(SaveInput::Rows(rows));
            }
        }
        self.save_pixels(drawing).map(SaveInput::Ready)
    }

    /// The same immutable crop and replacement rows serve Save and Copy.
    /// On any failure both commands fall back to a normal flattening.
    fn painted_rows(
        &mut self,
        drawing: u64,
        timing: RowRead,
    ) -> Option<Arc<snip_output::save::EditedPicture>> {
        if self.markup.doc.frame().is_some() {
            return None;
        }
        let bounds = self.markup.doc.crop().unwrap_or_else(|| self.full());
        let paint = match timing {
            RowRead::Ready => snip_render::ready_rows,
            RowRead::Wait => snip_render::painted_rows,
        };
        let rows = paint(
            &self.renderer,
            &self.picture,
            self.image.as_ref()?,
            &self.markup.doc,
            bounds,
        )?;
        let picture = Arc::new(snip_output::save::EditedPicture::new(
            Arc::clone(&self.picture),
            bounds,
            rows,
        )?);
        self.shared_output.remember_rows(drawing, &picture);
        Some(picture)
    }

    /// The automatic copy can supply a save of the same edit. Keep its
    /// ticket and timer in place until the usual handoff in `save_to`.
    fn save_pixels(&mut self, drawing: u64) -> Option<Arc<Bitmap>> {
        #[cfg(test)]
        if self.fail_flatten {
            return self.output_pixels();
        }
        if self.auto_copy
            && self.image.is_some()
            && !self.needs_recovery()
            && let Some(pending) = &mut self.copy_back
        {
            match self.shared_output.finish_read_back(drawing, pending) {
                Ok(Some(pixels)) => return Some(pixels),
                Ok(None) => {}
                Err(e) => {
                    warn!("editor: cannot finish the automatic copy for Save: {e}");
                    // Retry normally. If this also fails, no timer can
                    // finish the consumed read-back.
                    let fresh = self.output_pixels();
                    if fresh.is_none() {
                        self.drop_copy_back();
                        self.auto.not_copied();
                    }
                    return fresh;
                }
            }
        }
        self.output_pixels()
    }

    #[cfg(test)]
    fn save_to(&mut self, path: PathBuf, format: ImageFormat, how: Saving) -> bool {
        self.save_with(Replacement::new(path), format, how)
    }

    /// Saves the picture as it is now to `request`. Waiting (`how`), true once saved; in the
    /// background, the file is encoded and written on a thread of its own and its answer
    /// comes through [`Answers::saves`] ([`State::saved`]): true once it is under way. Saves
    /// are written in the order asked for, so an older drawing never lands on a newer one.
    fn save_with(&mut self, request: Replacement, format: ImageFormat, how: Saving) -> bool {
        if let Some(id) = self.capture {
            self.requests.push(EditorRequest::CaptureSaving(id));
        }
        self.saving_to = None;
        if request.path().file_name().is_none() {
            self.save_failed();
            return false;
        }
        let drawing = self.markup.doc.revision();
        let revision = SaveRevision {
            drawing,
            // Erase all can restore the original pixels at a different revision.
            original: uses_original_pixels(&self.markup.doc),
            framed: self.markup.doc.frame().is_some(),
        };
        let Some(b) = self.save_input(drawing, revision.original) else {
            self.save_failed();
            return false;
        };
        if revision.framed {
            self.markup.doc.finish_frame();
        }
        if self.auto_copy {
            if let SaveInput::Framed(output) = &b
                && self.drop_copy_back()
            {
                self.submit_picture(row_copy::Source::Framed(output.clone()), None);
            } else if let SaveInput::Ready(pixels) = &b
                && self.drop_copy_back()
            {
                // The hold already ended. No reason to wait for the same pixels twice.
                self.send_auto_copy(Arc::clone(pixels));
            } else if self.copy_due || self.auto.wanted() {
                self.saved_copy = Some((drawing, b.clone()));
            }
        }
        if how == Saving::Background {
            let answers = Arc::clone(&self.answers);
            let hwnd = self.hwnd.0 as isize;
            #[cfg(test)]
            let gate = self.save_gate.take();
            // Shared, so it is still here to wait for should the thread not start.
            let before = Arc::new(Mutex::new(self.save_running.take()));
            let earlier = Arc::clone(&before);
            // The session's end waits for it.
            let counted = crate::app::CountedWork::save();
            let background = request.clone();
            let pixels = b.clone();
            let job = move || {
                let _counted = counted;
                let earlier = earlier
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .take();
                if let Some(earlier) = earlier {
                    let _ = earlier.join();
                }
                #[cfg(test)]
                if let Some(gate) = gate {
                    let _ = gate.recv();
                }
                let started = Instant::now();
                let outcome = write_over(&pixels, &background, format);
                let finished = Instant::now();
                info!(
                    ms = finished.duration_since(started).as_secs_f64() * 1000.0,
                    "editor: encoded and written in the background"
                );
                answers
                    .saves
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push((revision, outcome, finished));
                // The file is written even if the window closed in the meantime.
                answers.wake(hwnd);
            };
            match std::thread::Builder::new()
                .name("snip-editor-save".into())
                .spawn(job)
            {
                Ok(running) => {
                    self.save_running = Some(running);
                    self.saving_to = Some((request, revision));
                    self.saves_out += 1;
                    return true;
                }
                // No thread: saved here, as before.
                Err(e) => warn!("editor: no thread to save on, saving here: {e}"),
            }
            self.save_running = before.lock().unwrap_or_else(PoisonError::into_inner).take();
        }
        self.finish_saves();
        let outcome = write_over(&b, &request, format);
        self.saved(revision, outcome, Instant::now(), false)
    }

    /// A successful write moves the clean point to its own revision, wherever
    /// Undo or Redo took the drawing while it ran. A failure leaves it alone.
    fn saved(
        &mut self,
        revision: SaveRevision,
        outcome: SaveOutcome,
        finished: Instant,
        newer_failed: bool,
    ) -> bool {
        self.failed_save = newer_failed || !matches!(outcome, SaveOutcome::Saved(_));
        match outcome {
            SaveOutcome::Saved(saved) => {
                info!("editor: saved");
                if let Some(id) = self.capture {
                    let path = revision.original.then(|| saved.clone());
                    self.requests
                        .push(EditorRequest::CaptureResolved(id, finished, path));
                }
                if !newer_failed {
                    self.show_toast(ToastKind::Done, "File saved".into());
                }
                self.markup.doc.mark_saved_revision(Some(revision.drawing));
                self.file = Some(saved);
                self.file_framed = revision.framed;
                let title = HSTRING::from(window_title(self.file.as_deref()));
                // SAFETY: our window; the string lives through the call.
                let _ = unsafe { SetWindowTextW(self.hwnd, &title) };
                true
            }
            SaveOutcome::NeedsOtherFolder {
                stage: snip_output::SaveStage::Superseded,
                ..
            } => {
                note_kept(|k| k.save_failed = true);
                self.show_toast(ToastKind::Problem, "A newer save replaced this file".into());
                false
            }
            SaveOutcome::NeedsOtherFolder { kind, .. } => {
                warn!(?kind, "editor: not saved");
                self.save_failed_with(save_failed_text(kind));
                false
            }
        }
    }

    /// A save failed: it says so in the toast, as every message of the window.
    fn save_failed(&mut self) {
        self.save_failed_with(SAVE_FAILED);
    }

    fn save_failed_with(&mut self, text: &'static str) {
        self.failed_save = true;
        note_kept(|k| k.save_failed = true);
        self.end_press();
        warn!("editor: {text}");
        self.show_toast(ToastKind::Problem, text.into());
    }

    // ---------- Closing ----------

    fn bring_forward(&mut self, action: &'static str) {
        if self.show {
            let fs_before = (self.fg_hooks.full_screen_app)();
            if (self.fg_hooks.is_iconic)(self.hwnd) {
                (self.fg_hooks.show_window)(self.hwnd, SW_RESTORE);
            }
            let after_fg = (self.fg_hooks.foreground)();
            match decide_editor_foreground(
                self.hwnd.0 as isize,
                fs_before,
                after_fg,
                self.fg_hooks.full_screen_app,
                self.fg_hooks.foreground,
            ) {
                EditorForegroundDecision::AlreadyInFront { .. } => {}
                EditorForegroundDecision::Skip => {
                    info!(
                        "editor: foreground switched away from full-screen game during {action}; skipping takeover"
                    );
                }
                EditorForegroundDecision::HelperThread { game_hwnd } => {
                    let before = (self.fg_hooks.describe_window)(game_hwnd);
                    if !self.queue_foreground_on_helper(game_hwnd, before.clone()) {
                        warn!(
                            before,
                            "editor: {action} could not queue foreground switch on helper"
                        );
                    }
                }
                EditorForegroundDecision::Sync => {
                    let _ = (self.fg_hooks.set_foreground)(self.hwnd);
                }
            }
        }
    }

    fn is_modified(&self) -> bool {
        self.saves_out != 0 || self.markup.doc.is_modified() || self.markup.label_modified()
    }

    fn needs_file(&self, ending: bool) -> bool {
        self.file.is_none() && (self.failed_save || (ending && self.source == EditorSource::Paste))
    }

    /// The window's close button, Alt+F4: with unsaved changes, asks first (the question in
    /// the window, Windows' task dialog when its swap chain is lost); Save without a file
    /// is Save as. While a save of the drawing as it is still runs, the window only hides, and
    /// closes once the file is written; should that fail, it comes back and says so. A save of
    /// an older drawing is waited for first: the question comes after it.
    fn close_asked(&mut self, ending: bool) {
        self.stop_share();
        self.leave_spot();
        if self.asking() || self.closing || self.close_after_save() || !self.finish_saves() {
            return;
        }
        self.auto.note(self.markup.finish_label(true));
        if self.markup.doc.is_modified() || self.needs_file(ending) {
            self.end_press();
            if self.can_ask_in_window() {
                self.ask_unsaved();
                return;
            }
            match snip_win::ask_unsaved(self.hwnd.0 as isize) {
                CloseChoice::Cancel => {
                    note_kept(|k| k.cancelled = true);
                    return;
                }
                CloseChoice::Save => {
                    if !self.save_over_file(Saving::Wait) {
                        note_kept(|k| k.cancelled = true);
                        return;
                    }
                }
                CloseChoice::Discard => self.discard_capture(),
            }
        }
        self.close_now();
    }

    /// Hides the window until the save of its drawing as it is ends, if one still runs;
    /// whether it did.
    fn close_after_save(&mut self) -> bool {
        let running = self.save_running.as_ref().is_some_and(|t| !t.is_finished());
        if !running
            || self.saves_out == 0
            || self.markup.label_modified()
            || self
                .saving_to
                .as_ref()
                .is_none_or(|(_, revision)| self.markup.doc.revision() != revision.drawing)
        {
            return false;
        }
        // SAFETY: our window, on its thread; closing it ends the timer.
        if unsafe { SetTimer(Some(self.hwnd), CLOSING_TIMER, 250, None) } == 0 {
            return false;
        }
        self.closing = true;
        self.cancel_foreground_helper();
        self.flush_closing_copy();
        self.hide_tooltip();
        if self.show {
            (self.fg_hooks.show_window)(self.hwnd, SW_HIDE);
        }
        info!("editor: hidden, closes once its save ends");
        true
    }

    /// The hidden window's save ended, `saved` false when it failed (or it is waited for
    /// here): the window closes only with its drawing in the file. Otherwise it comes back:
    /// with the failure's message, or asking as any close does.
    fn finish_closing(&mut self, saved: bool) {
        self.closing = false;
        // SAFETY: our window and timer.
        let _ = unsafe { KillTimer(Some(self.hwnd), CLOSING_TIMER) };
        let saved = saved && self.finish_saves();
        if saved && !self.failed_save && !self.markup.doc.is_modified() {
            self.close_now();
            return;
        }
        warn!("editor: back, its save failed");
        if self.show {
            // Never over a full-screen game: there it only shows again behind it.
            let (game, minimized) = (
                (self.fg_hooks.full_screen_app)().is_some(),
                (self.fg_hooks.is_iconic)(self.hwnd),
            );
            let how = match (game, minimized) {
                (true, _) => SW_SHOWNA,
                (false, true) => SW_RESTORE,
                (false, false) => SW_SHOW,
            };
            (self.fg_hooks.show_window)(self.hwnd, how);
        }
        self.whole = true;
        if saved {
            self.close_asked(false);
        }
    }

    /// Cancels any queued or retrying helper-thread foreground request for this window.
    fn cancel_foreground_helper(&mut self) {
        self.foreground_gate.cancel();
        self.foreground_pending = None;
    }

    fn take_or_alloc_reply(&mut self) -> ForegroundReplySlot {
        if let Some(mut slot) = self.reusable_reply.take()
            && slot.try_reset()
        {
            return slot;
        }
        ForegroundReplySlot::new()
    }

    fn recycle_reply(&mut self, mut slot: ForegroundReplySlot) {
        if slot.try_reset() || self.reusable_reply.is_none() {
            self.reusable_reply = Some(slot);
        }
    }

    /// Initial requests and retries each need a fresh token and generation.
    fn submit_foreground_request(
        &mut self,
        expected_foreground: isize,
    ) -> Option<(usize, ForegroundReplySlot)> {
        self.foreground_gen = self.foreground_gen.wrapping_add(1).max(1);
        let generation = self.foreground_gen;
        let token = self.foreground_gate.next_token();
        let reply = self.take_or_alloc_reply();
        let req = ForegroundRequest {
            hwnd: self.hwnd.0 as isize,
            msg: WM_EDITOR_FOREGROUND_DONE,
            wparam: generation,
            expected_foreground,
            token,
            reply: reply.clone(),
            restore_revoke: None,
            over_game: true,
        };
        if !(self.fg_hooks.take_foreground_on_helper)(req) {
            self.recycle_reply(reply);
            self.foreground_gate.cancel();
            return None;
        }
        Some((generation, reply))
    }

    /// Queues an off-thread foreground acquisition over `expected_foreground` so the UI
    /// thread never attaches to a full-screen game's input queue.
    fn queue_foreground_on_helper(&mut self, expected_foreground: isize, before: String) -> bool {
        let Some((generation, reply)) = self.submit_foreground_request(expected_foreground) else {
            self.foreground_pending = None;
            return false;
        };
        self.foreground_pending = Some(EditorForegroundPending {
            generation,
            expected_foreground,
            before,
            since: Instant::now(),
            attempts: 1,
            reply,
        });
        true
    }

    /// Finishes an off-thread foreground acquisition once the helper posts
    /// [`WM_EDITOR_FOREGROUND_DONE`]. Raises the editor above the game and releases any
    /// game cursor clip only once foreground ownership is confirmed.
    fn on_foreground_done(&mut self, generation: usize, set: bool) {
        if self.closed {
            self.foreground_pending = None;
            return;
        }
        // Match the generation BEFORE removing `foreground_pending` so a stale reply from an
        // earlier request never discards a newer acquisition (e.g. from `ask_close`).
        let Some(p) = self
            .foreground_pending
            .take_if(|p| p.generation == generation)
        else {
            return;
        };
        // Principle 2: inspect EVERY HWND observed by the worker during backoff/attach/settle;
        // any foreign observation aborts takeover even if the game returned before dispatch.
        let worker_reply = p.reply.take();
        self.recycle_reply(p.reply);
        if let Some(reply) = worker_reply
            && reply.observed.iter().any(|&worker_fg| {
                worker_fg != 0
                    && worker_fg != self.hwnd.0 as isize
                    && worker_fg != p.expected_foreground
            })
        {
            info!(
                observations = reply.observed.len(),
                attempts = p.attempts,
                "editor: foreground worker observed foreign switch; aborting takeover"
            );
            return;
        }
        let (visible, current) = (
            (self.fg_hooks.is_visible)(self.hwnd),
            (self.fg_hooks.foreground)(),
        );
        if !visible {
            return;
        }
        let waited_ms = p.since.elapsed().as_secs_f64() * 1000.0;
        if current == self.hwnd.0 as isize {
            let r = (self.fg_hooks.raise_shown)(self.hwnd.0 as isize);
            if (self.fg_hooks.foreground)() == self.hwnd.0 as isize {
                (self.fg_hooks.set_focus)(self.hwnd);
                (self.fg_hooks.free_clip)();
                info!(
                    waited_ms,
                    attempts = p.attempts,
                    set,
                    before = p.before,
                    raised = r.raised,
                    covered_before = ?r.covered_before,
                    covered_after = ?r.covered_after,
                    "editor: in front (helper)"
                );
            } else {
                warn!(
                    waited_ms,
                    attempts = p.attempts,
                    set,
                    before = p.before,
                    raised = r.raised,
                    "editor: foreground left during raise_shown; keeping clip and focus untouched"
                );
            }
            return;
        }
        if p.attempts < EDITOR_FOREGROUND_RETRIES
            && p.expected_foreground != 0
            && current == p.expected_foreground
            && let Some((generation, reply)) = self.submit_foreground_request(p.expected_foreground)
        {
            self.foreground_pending = Some(EditorForegroundPending {
                generation,
                expected_foreground: p.expected_foreground,
                before: p.before,
                since: p.since,
                attempts: p.attempts + 1,
                reply,
            });
            return;
        }
        warn!(
            waited_ms,
            attempts = p.attempts,
            set,
            before = p.before,
            "editor: shown but not in front (helper)"
        );
    }

    fn discard_capture(&mut self) {
        if let Some(id) = self.capture.take() {
            self.requests
                .push(EditorRequest::CaptureResolved(id, Instant::now(), None));
        }
    }

    /// Closes the window, whatever its changes.
    fn close_now(&mut self) {
        self.stop_share();
        if let Some(mut uia) = self.automation.take() {
            uia.forget(self.hwnd);
        }
        self.forget_text_reply();
        self.cancel_foreground_helper();
        // A scan under way is dropped: its result never reaches the closed window.
        self.cancel_scan();
        // So is an automatic copy still on the graphics card.
        self.drop_copy_back();
        self.flush_closing_copy();
        if let Some(trace) = &mut self.trace {
            trace.flush();
        }
        self.closed = true;
        self.press_boost = None;
        self.anim_boost = None;
        self.pacer.disarm_cooldown();
        // The blurs' scratch bitmaps and the ink tessellations go back to the video memory
        // now, not when Core next drops closed editors.
        if let Some(t) = &mut self.target {
            t.trim();
        }
        // SAFETY: our window, on its thread; the state pointer is cleared first, so the
        // messages of its destruction get the default handling.
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TOOLTIP_TIMER);
            let _ = KillTimer(Some(self.hwnd), ZOOM_CHIP_TIMER);
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.hwnd);
        }
        info!("editor: closed");
    }

    // ---------- Window changes ----------

    fn relayout(&mut self) {
        // A live placement belongs to the old transform. Keep the existing
        // cancellation path for it, including capture and keyboard ownership.
        if self.dragging_light() {
            self.leave_spot();
        } else if self.spotting() {
            self.spot_cancel();
        }
        let panel = self
            .markup
            .flyout
            .as_ref()
            .map(|f| f.kind)
            .filter(|kind| matches!(kind, FlyoutKind::Frame(_) | FlyoutKind::Spotlight(_)));
        if let Ok(l) = single_layout(self.client, self.scale) {
            self.layout = l;
        }
        let formatting = self.markup.pinned_format().is_some()
            || matches!(
                self.markup.flyout.as_ref().map(|f| f.kind),
                Some(FlyoutKind::Caption(_))
            );
        if panel.is_none() {
            self.markup.close_flyout();
        }
        self.hide_tooltip();
        self.markup.set_row(self.scale, self.client.w as i32);
        if let Some(kind) = panel {
            self.markup.open_flyout_of(kind, &self.layout);
        } else if formatting {
            self.markup.open_format_bar(&self.layout);
        }
        self.picker_bar_again();
        self.place_question();
    }

    fn resized(&mut self) {
        let size = frame_client_size(self.hwnd.0 as isize);
        if size == self.client || size.w == 0 || size.h == 0 {
            return;
        }
        self.client = size;
        if let Some(t) = self.target.as_mut()
            && let Err(e) = t.resize(size)
        {
            warn!("editor: cannot resize the swap chain: {e}");
        }
        self.relayout();
        self.place_frame_panel();
        if self.fitted {
            self.fit();
        } else {
            self.clamp();
        }
        self.whole = true;
        // At once, so the window never shows a stretched or missing frame while resized.
        self.place_chips();
        self.paint_logged(false);
    }

    /// WM_DPICHANGED, before the window takes its suggested rectangle (the window
    /// procedure applies it with the state free): the new scale, and the command row at
    /// it, so the least size asked for then is the new scale's.
    fn dpi_changing(&mut self, scale: u32) {
        self.scale = scale;
        self.markup.set_row(self.scale, self.client.w as i32);
    }

    /// WM_DPICHANGED, after the window took its new rectangle (its WM_SIZE recorded the
    /// size): laid out again at the new scale.
    fn dpi_changed(&mut self) {
        self.pacer.invalidate_display();
        self.leave_spot();
        if matches!(
            self.markup.flyout.as_ref().map(|f| f.kind),
            Some(FlyoutKind::Frame(_))
        ) {
            self.markup.close_flyout();
        }
        self.relayout();
        // Without a new size nothing else gives the closed panel's room back.
        self.place_frame_panel();
        self.whole = true;
    }

    fn min_size(&self, lp: LPARAM) {
        let bar = self.markup.natural_toolbar(self.scale);
        let row = command_row_min_width(&bar);
        // Low enough for every flyout to open under its button inside the window.
        let flyouts = command_row_min_height(&bar);
        let client = Rect {
            left: 0,
            top: 0,
            right: row,
            bottom: self.px(MIN_CLIENT_HEIGHT_DIP).max(flyouts),
        };
        let outer = frame_outer_for(client, self.scale * 96 / 100);
        snip_win::message_data::update::<MINMAXINFO>(lp, |info| {
            info.ptMinTrackSize.x = outer.right - outer.left;
            info.ptMinTrackSize.y = outer.bottom - outer.top;
        });
    }

    /// Windows' "Transparency effects" or energy saver may have changed: flyouts follow.
    fn acrylic_changed(&mut self) {
        if self.acrylic_fixed {
            return;
        }
        self.set_acrylic(snip_win::acrylic_allowed());
    }

    fn set_acrylic(&mut self, now: bool) {
        if now != self.acrylic {
            self.acrylic = now;
            // Made again with the next frame, if it needs one.
            self.pinned_scene = None;
            self.make_flyout_scene();
            self.make_toast_scene();
            self.make_picker_scene();
            self.whole = true;
        }
    }

    /// Windows' "Animation effects" is `on` (read again when a setting changed): turned
    /// off, everything that moves is where it was going at once and nothing asks for
    /// frames; turned on, nothing replays.
    fn animations_changed(&mut self, on: bool) {
        if on == self.animations {
            return;
        }
        self.animations = on;
        if !on {
            if self.spot.is_some() {
                self.spot_history(true);
                self.stop_spot_motion();
            }
            self.stop_frame_motion();
        }
        self.magnifier_fade.set_enabled(on);
        self.crop_motion.set_enabled(on);
        self.chip_copies.set_enabled(on);
        self.flyout_motion.set_enabled(on);
        self.row_looks.set_enabled(on);
        self.flyout_looks.set_enabled(on);
        self.tip_motion.set_enabled(on);
        self.zoom_chip_motion.set_enabled(on);
        self.words_motion.set_enabled(on);
        self.chips_motion.set_enabled(on);
        self.row_motion.set_enabled(on);
        self.question_motion.set_enabled(on);
        self.question_looks.set_enabled(on);
        if let Some(p) = &mut self.picker {
            p.motion.set_enabled(on);
        }
        if !on {
            self.zoom_glide = None;
            self.picker_leaving = None;
            if self.picker.is_none() {
                self.picker_scene = None;
            }
        }
        self.whole = true;
        self.schedule();
    }

    fn theme_changed(&mut self) {
        self.dark = snip_win::is_dark_mode();
        self.accent = snip_render::contrast::accent_for_theme(self.dark);
        self.acrylic_changed();
        snip_win::set_dark_frame(self.hwnd.0 as isize, self.dark);
        self.whole = true;
    }

    fn set_cursor(&self) {
        use crate::markup::LabelCursor;
        let shape = if let Some(cursor) = self.markup.held_label_cursor() {
            match cursor {
                LabelCursor::Text => IDC_IBEAM,
                LabelCursor::Handle(h) => cursor_of(h),
            }
        } else if self.pan_drag.is_some() {
            IDC_SIZEALL
        } else if let Some(d) = self.crop_drag {
            cursor_of(d.handle)
        } else if self.crop.is_none()
            && !self.markup.scan_text_on()
            && self.markup.tools.tool() != Tool::Text
        {
            IDC_ARROW
        } else if self.markup.scan_text_on() && self.crop.is_none() && self.markup.selecting_text()
        {
            IDC_IBEAM
        } else {
            let mut p = POINT::default();
            // SAFETY: `p` is a live local; our window.
            let pos = unsafe {
                windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p)
                    .ok()
                    .map(|()| ScreenToClient(self.hwnd, &mut p))
            };
            let here = Point { x: p.x, y: p.y };
            if pos.is_some()
                && !self.over_controls(here)
                && let Some(on) = self.crop_on_screen()
                && let Some(h) = crop_handle_at(on, here, self.px(8.0))
            {
                cursor_of(h)
            } else if pos.is_some()
                && self.markup.editing_label()
                && !self.over_controls(here)
                && let Some(h) = self.markup.label_handle(self.picture_at(here))
            {
                cursor_of(h)
            } else if pos.is_some()
                && self.crop.is_none()
                && !self.over_controls(here)
                && self.chip_at(here).is_none()
                && self.on_picture(here)
                && if self.markup.scan_text_on() {
                    self.scan
                        .shared
                        .word_under(&self.text, self.picture_at(here))
                        .is_some()
                } else {
                    self.markup.tools.tool() == Tool::Text
                }
            {
                IDC_IBEAM
            } else {
                IDC_ARROW
            }
        };
        // SAFETY: shared cached system cursor handle.
        unsafe { SetCursor(cached_system_cursor(shape)) };
    }

    // ---------- Toast ----------

    /// Shows `text`, any message of the window, of `kind`, as the toast under the command
    /// row, replacing one showing: the overlay's toast beside its bars, the same look and
    /// motion ([`bar_toast`]).
    fn show_toast(&mut self, kind: ToastKind, text: Cow<'static, str>) {
        let text = message_text(text);
        let measured = measure_toast_text(&self.renderer, &text, self.scale).unwrap_or_else(|e| {
            warn!("editor: cannot measure the toast's text: {e}");
            ToastText::line(text.chars().count() as f32 * self.px(7.5) as f32)
        });
        // The one showing goes where it is: its area repaints with the new one's.
        if let Some(t) = self.toast_shown() {
            self.parts.push(t.area());
        }
        self.toast = Some(ShownToast {
            since: self.frame_now(),
            kind,
            text,
            measured: (measured, self.scale),
            dismissed: None,
        });
        // Reserve the note's resting place before reading its backdrop. Keep the
        // chips still when it fades away, until the next view change.
        if !self.text.qr().is_empty() {
            if self.toast_shown().is_some_and(|toast| {
                self.scan
                    .chips
                    .iter()
                    .any(|c| c.rect.intersect(&toast.rest).is_some())
            }) {
                self.scan.chips_for = None;
            }
            self.place_chips();
        }
        self.make_toast_scene();
        self.toast_frame();
    }

    /// A flyout or a menu opened: the toast showing gives way, the Windows way, fading out
    /// at once over Fluent's fast 167 ms without moving ([`bar_toast`]).
    fn dismiss_toast(&mut self) {
        let now = self.frame_now();
        if let Some(t) = &mut self.toast
            && t.dismissed.is_none()
        {
            t.dismissed = Some(now);
            self.toast_frame();
        }
    }

    /// The area under the toast its acrylic reads: where it rests, grown by the blur's
    /// reach (three standard deviations), inside the window.
    fn toast_scene_area(&self) -> Option<Rect> {
        let t = self.toast_shown()?;
        let client = Rect {
            left: 0,
            top: 0,
            right: self.client.w as i32,
            bottom: self.client.h as i32,
        };
        grow(t.rest, self.px(ACRYLIC_REACH_DIP)).intersect(&client)
    }

    /// What decides the picture of the canvas in `area` under a panel, besides the drawing,
    /// Scan text's words and chips, which [`State::under`] tells by where they changed: where
    /// it is, the view, the crop, the scale, the theme and the accent.
    fn canvas_key(&self, area: Rect) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        area.hash(&mut h);
        let v = self.view();
        (
            v.scale.to_bits(),
            v.offset.x.to_bits(),
            v.offset.y.to_bits(),
        )
            .hash(&mut h);
        (self.visible(), self.crop).hash(&mut h);
        (self.dark, self.mica, self.client.w, self.client.h).hash(&mut h);
        (self.accent, snip_render::contrast::generation(), self.scale).hash(&mut h);
        if self.sheet().is_some() {
            self.markup.doc.revision().hash(&mut h);
        }
        self.wheeling.hash(&mut h);
        h.finish()
    }

    /// Whether `scene`, the picture of the canvas in `area` under a panel, is out of date:
    /// what its key holds changed, or one of `changed` (window pixels where the canvas
    /// changed: an edit, Scan text's highlights or chips) that it does not show yet lies
    /// under it. Other repaints leave it.
    fn canvas_scene_stale(
        &self,
        area: Option<Rect>,
        scene: Option<&FlyoutScene>,
        changed: &[Rect],
    ) -> bool {
        match (area, scene) {
            (Some(area), Some(scene)) => {
                scene.key != self.canvas_key(area)
                    || changed
                        .iter()
                        .skip(scene.seen)
                        .any(|c| c.intersect(&scene.area()).is_some())
            }
            (Some(_), None) => true,
            (None, _) => false,
        }
    }

    /// Where the picker's bar and its menu paint, shadows included.
    fn picker_area(&self) -> Option<Rect> {
        let k = self.picker.as_ref()?;
        let mut r = k.bar.rect;
        // The menu while open, and while it fades out once closed.
        if k.bar.menu_open() || k.motion.menu_closing(self.frame_now()) {
            r = r.union(&k.bar.menu.rect);
        }
        Some(grow(r, self.px(SHADOW_REACH_DIP)))
    }

    /// The area under the picker's bar and its menu (open or not) its acrylic reads, grown
    /// by the blur's reach, inside the window.
    fn picker_scene_area(&self) -> Option<Rect> {
        self.picker_scene_area_of(&self.picker.as_ref()?.bar)
    }

    /// [`State::picker_scene_area`] of the picker's bar `bar`.
    fn picker_scene_area_of(&self, bar: &Bar) -> Option<Rect> {
        let client = Rect {
            left: 0,
            top: 0,
            right: self.client.w as i32,
            bottom: self.client.h as i32,
        };
        let r = bar.rect.union(&bar.menu.rect);
        grow(r, self.px(ACRYLIC_REACH_DIP)).intersect(&client)
    }

    /// Paints what the window shows under the picker's bar and its menu off-screen, for
    /// their acrylic. None without acrylic or without the bar.
    fn make_picker_scene(&mut self) {
        if self.picker.is_none() && self.picker_scene.is_some() {
            // A departing bar keeps its picture until the fade ends.
            return;
        }
        self.picker_scene = None;
        if !self.acrylic {
            return;
        }
        let area = self.picker_scene_area().or_else(|| {
            // A graphics reset can also fall during the exit animation.
            let (bar, _) = self.picker_leaving.as_ref()?.bar_ghost(self.frame_now())?;
            self.picker_scene_area_of(&bar)
        });
        let Some(area) = area else {
            return;
        };
        self.paint_picker_scene(area);
    }

    fn paint_picker_scene(&mut self, area: Rect) {
        match self.scene_under(area) {
            Ok(target) => {
                self.picker_scene = Some(FlyoutScene {
                    target,
                    origin: Point {
                        x: area.left,
                        y: area.top,
                    },
                    key: self.canvas_key(area),
                    seen: self.under.len(),
                });
            }
            Err(e) => warn!("editor: cannot paint under the colour picker's bar: {e}"),
        }
    }

    /// Paints what the window shows under the toast where it rests (the canvas, on Mica's
    /// base colour) off-screen, for its acrylic, then makes its blurred backdrop and its
    /// shadow ([`State::toast_backdrop`]) before its next frame, painting nothing: its
    /// frames then only move and fade pictures already made. Without acrylic, its shadow
    /// only.
    fn make_toast_scene(&mut self) {
        self.toast_scene = None;
        if self.toast.is_none() {
            return;
        }
        let started = Instant::now();
        if self.acrylic
            && let Some(area) = self.toast_scene_area()
        {
            match self.scene_under(area) {
                Ok(target) => {
                    self.toast_scene = Some(FlyoutScene {
                        target,
                        origin: Point {
                            x: area.left,
                            y: area.top,
                        },
                        key: self.canvas_key(area),
                        seen: self.under.len(),
                    });
                }
                Err(e) => warn!("editor: cannot paint under the toast: {e}"),
            }
        }
        #[cfg(test)]
        {
            self.toast_scenes += 1;
        }
        let Some(mut target) = self.target.take() else {
            return;
        };
        if let Some(t) = self.toast_shown().map(|t| t.at_rest()) {
            let nowhere = RectF {
                left: 0.0,
                top: 0.0,
                right: 0.0,
                bottom: 0.0,
            };
            let scene = self
                .toast_scene
                .as_ref()
                .map(|s| (s.target.as_image(), s.origin));
            let behind = scene.as_ref().map(|(image, origin)| Behind {
                image,
                origin: *origin,
            });
            let prepared = target.begin().and_then(|mut p| {
                p.clip(nowhere, |p| {
                    paint_bar_toast(p, &t, self.dark, &self.toast_backdrop, behind)
                });
                p.finish()
            });
            if let Err(e) = prepared {
                warn!("editor: cannot prepare the toast: {e}");
            }
        }
        self.target = Some(target);
        // The processor's part: the graphics card runs the blur after.
        debug!(
            us = started.elapsed().as_micros() as u64,
            scale = self.scale,
            acrylic = self.toast_scene.is_some(),
            "editor: toast backdrop made"
        );
    }

    /// The toast now: 8 DIPs under the command row, centred in the window, over the canvas.
    fn toast_shown(&self) -> Option<BarToast<'_>> {
        let t = self.toast.as_ref()?;
        let canvas = self.canvas();
        let anchor = ToastAnchor {
            bar: Rect {
                left: canvas.left,
                top: 0,
                right: canvas.right,
                bottom: canvas.top,
            },
            side: ToastSide::Below,
        };
        let message = ToastMessage {
            kind: t.kind,
            text: &t.text,
        };
        let (text, at) = t.measured;
        let text = text.rescaled(at, self.scale);
        let since = self.frame_now().saturating_duration_since(t.since);
        let dismissed = t.dismissed.map(|d| d.saturating_duration_since(t.since));
        bar_toast(
            anchor,
            message,
            text,
            canvas,
            self.scale,
            since,
            dismissed,
            self.animations,
        )
    }

    /// After a frame, at its timer, or as it appears: a toast that comes in or fades out
    /// asks for the display's next frame (its area again), one that has gone for a last
    /// frame without it, one that holds for its timer.
    fn toast_frame(&mut self) {
        let Some(t) = &self.toast else { return };
        let since = self.frame_now().saturating_duration_since(t.since);
        let hold = t.kind.hold();
        let dismissed = t.dismissed.map(|d| d.saturating_duration_since(t.since));
        let Some(shown) = self.toast_shown() else {
            self.toast = None;
            self.toast_scene = None;
            // A crowded group can use the space the notice just vacated.
            if self.scan.chips_overflow {
                self.scan.chips_for = None;
                self.schedule_pending = true;
            }
            self.deferred = true;
            return;
        };
        if toast_moving(since, hold, dismissed, self.animations) {
            self.parts.push(shown.area());
            self.deferred = true;
            return;
        }
        let leaves = toast_leaves(hold, dismissed, self.animations);
        let next = if since < leaves {
            leaves - since
        } else {
            toast_gone(hold, dismissed, self.animations).saturating_sub(since)
        };
        let ms = u32::try_from(next.as_millis()).unwrap_or(u32::MAX).max(1);
        // SAFETY: our window and timer.
        unsafe { SetTimer(Some(self.hwnd), TOAST_TIMER, ms, None) };
    }

    // ---------- Tooltips ----------

    fn show_tooltip(&mut self) {
        self.tooltip_after = None;
        // SAFETY: our window and timer.
        let _ = unsafe { KillTimer(Some(self.hwnd), TOOLTIP_TIMER) };
        let Some(target) = self.resting else {
            return;
        };
        let bounds = Rect {
            left: 0,
            top: 0,
            right: self.client.w as i32,
            bottom: self.client.h as i32,
        };
        let shown = match target {
            // A QR chip's Copy says what it copies.
            TipTarget::Chip(id) => self
                .shown_chips()
                .iter()
                .find(|c| c.copy.id == id)
                .and_then(|c| chip_tooltip(c, id, bounds).map(|t| (t, c.rect))),
            TipTarget::Bar(id) => self
                .picker
                .as_ref()
                .and_then(|k| tooltip_for(&k.bar, id, bounds).map(|t| (t, k.bar.rect))),
            _ => self.markup.markup_tip(target, self.scale, bounds),
        };
        let (tooltip, area) = shown.unzip();
        self.tooltip = tooltip;
        if area.is_some() {
            self.tip_warm = area;
        }
    }

    fn hide_tooltip(&mut self) {
        self.tooltip_after = None;
        self.tooltip = None;
        self.tip_warm = None;
        if self.resting.take().is_some() {
            // SAFETY: our window and timer.
            let _ = unsafe { KillTimer(Some(self.hwnd), TOOLTIP_TIMER) };
        }
    }

    // ---------- Frames ----------

    fn shown_now(&self) -> Shown {
        Shown {
            bar: self
                .markup
                .shown_toolbar()
                .map(|b| print_of(&(b, self.row_focus), b.rect)),
            pinned_format: self.markup.pinned_format().map(|f| print_of(f, f.rect)),
            flyout: self.markup.flyout.as_ref().map(|f| {
                // Which flyout and where: one that only shows something else (a new pick,
                // a switch turned, another shape) has not opened again.
                // Docked panels move with the edge while resizing. Reuse
                // their resources instead of preparing a new entrance.
                let at = (!matches!(f.kind, FlyoutKind::Frame(_) | FlyoutKind::Spotlight(_)))
                    .then_some((f.rect.left, f.rect.top));
                let which = (std::mem::discriminant(&f.kind), at);
                (
                    print_of(&(f, self.flyout_focus), f.rect),
                    print_of(&which, f.rect).hash,
                )
            }),
            tooltip: self.tooltip.as_ref().map(|t| print_of(t, t.rect)),
            zoom_chip: self.zoom_chip.as_ref().map(|t| print_of(t, t.rect)),
            magnifier: self
                .magnifier
                .as_ref()
                .map(|(m, cells)| print_of(&(m, &cells.size, &cells.bgra), m.area())),
            crop: self.crop_on_screen(),
            toast: self.toast_shown().map(|t| print_of(&t, t.area())),
            words: self.shown_words().map(|(_, lines, origin)| WordsShown {
                revision: self.scan.shared.revision,
                lines: lines.id(),
                origin,
                selected: self.scan.shared.selected,
                hovered: self.scan.shared.hovered,
            }),
            chips: self.chips_print(),
            picker: self
                .picker
                .as_ref()
                .zip(self.picker_area())
                .map(|(k, area)| (print_of(&(&k.bar, k.focus), area), k.bar.menu_open())),
        }
    }

    /// The chips that show, with the button hovered, and where they paint (shadows
    /// included); `None` without any.
    fn chips_print(&self) -> Option<Print> {
        let chips = self.shown_chips();
        let reach = self.px(SHADOW_REACH_DIP);
        let area = chips
            .iter()
            .map(|c| grow(c.rect, reach))
            .reduce(|a, b| a.union(&b))?;
        Some(print_of(&(chips, self.scan.shared.chip_hover), area))
    }

    /// Where Scan text's highlights changed from `a` to `b`, in window pixels: when only
    /// the selection changed, the lines it changed ([`WordLines::changed`]); otherwise the
    /// whole canvas, as they lie on the picture, under its drawing. A zoom or a scroll
    /// repaints the canvas by itself ([`State::set_view`]).
    fn words_parts(&self, a: Option<WordsShown>, b: Option<WordsShown>) -> Vec<Rect> {
        let canvas = self.canvas();
        if let (Some(a), Some(b), Some((_, lines, origin))) = (a, b, self.shown_words())
            && a.lines == b.lines
            && a.origin == b.origin
            && lines.id() == b.lines
            && origin == b.origin
        {
            let place = self.words_view(origin);
            return lines
                .changed_with_hover(a.selected, b.selected, a.hovered, b.hovered)
                .into_iter()
                .filter_map(|band| {
                    grow(place.to_target(band), TEXT_LAYER_REACH_PX).intersect(&canvas)
                })
                .collect();
        }
        vec![canvas]
    }

    /// From the pixels of the part read, whose top-left lies at `origin` of the picture, to
    /// window pixels.
    fn words_view(&self, origin: Point) -> ViewTransform {
        let view = self.view();
        ViewTransform {
            scale: view.scale,
            offset: PointF {
                x: view.offset.x + origin.x as f32 * view.scale,
                y: view.offset.y + origin.y as f32 * view.scale,
            },
        }
    }

    /// Now, for the VRR pacer's input and present times: the real clock, or in a test the
    /// time it set, so pacing tests don't depend on how fast the machine runs them.
    fn pacer_now(&self) -> Instant {
        #[cfg(test)]
        if let Some(now) = self.pacer_clock {
            return now;
        }
        Instant::now()
    }

    /// Now, for a frame's motion (what fades, and whether the next frame is needed). One time
    /// for the whole of a frame: were it read again to decide whether another is needed, a
    /// motion ending between the two would stop at a frame that fell short of its end.
    /// Outside a frame the real clock, or in a test the time it set, so a fade's tests don't
    /// depend on how fast the machine paints.
    fn frame_now(&self) -> Instant {
        #[cfg(test)]
        if let Some(now) = self.frame_clock {
            return now;
        }
        self.frame_time.unwrap_or_else(Instant::now)
    }

    /// Collects what changed since the last frame and paints it now if the display can
    /// take a frame, else when it can ([`Editor::on_frame`]).
    fn schedule(&mut self) {
        // With no target there is no frame signal to wait for. Retry
        // before deciding whether painting can be deferred.
        if let Some((after, _)) = self.recover_after {
            if !self.closed && !self.closing && self.frame_now() >= after && self.recover() {
                self.paint_logged(false);
            }
            return;
        }
        let driven = self.driven();
        let in_hand = self.frame_in_hand;
        if self.show && self.pacer.is_vrr_active() {
            self.pacer.ensure_nominal(self.hwnd);
            let now = self.pacer_now();
            if self.pacer.needs_idle_recheck(now) {
                let comp = self.sample_for_recheck();
                self.pacer
                    .finish_idle_recheck(now, comp, vblank_guard::qpc_freq());
            } else if driven && self.pacer.needs_active_recheck(now) {
                let (swap, comp) = self.sample_for_active_recheck();
                self.pacer
                    .finish_active_recheck(now, swap, comp, vblank_guard::qpc_freq());
            }
            if self.pacer.input_immediate_due(now) {
                self.pacer.disarm_cooldown();
                self.schedule_pending = false;
                self.collect_changes();
                if !self.whole && self.parts.is_empty() {
                    self.deferred = false;
                    return;
                }
                self.present_immediate_next = true;
                if self.trace.is_some() {
                    self.trace_trigger = EditorTrigger::Input;
                    self.trace_woke_qpc = Some(vblank_guard::qpc_now());
                }
                self.paint_logged(false);
                return;
            }
            if driven
                && self.pacer.is_vrr_active()
                && self.last.is_some()
                && self.pacer.arm_drag_cooldown(now).is_some()
            {
                // Coalesce rapid drag input inside the minimum VRR interval onto a lazy
                // one-shot timer (SyncInterval = 0) instead of falling onto frame_waitable
                // (SyncInterval = 1), which would interleave non-discardable presents and
                // build a multi-frame DWM queue backlog on FLIP_SEQUENTIAL swap chains.
                self.schedule_pending = true;
                self.deferred = true;
                return;
            }
            self.pacer.disarm_cooldown();
        }
        // During a paced drag or wheel burst on a shown window, `presents_now` always defers
        // to the swap chain's next frame signal: coalesce `shown_now()` diffing to once per
        // frame in `paint_now` instead of running on every 1-8 kHz mouse move. With the
        // signal in hand already, no other comes: this change paints now.
        if driven && self.show && self.last.is_some() && !in_hand {
            self.schedule_pending = true;
            self.deferred = true;
            return;
        }
        self.schedule_pending = false;
        self.collect_changes();
        if !self.whole && self.parts.is_empty() {
            return;
        }
        let target = &mut self.target;
        let mut took_signal = false;
        if in_hand
            || presents_now(self.show, driven, || {
                took_signal = target.as_mut().is_some_and(Target::frame_ready);
                took_signal
            })
        {
            if self.trace.is_some() {
                self.trace_trigger = EditorTrigger::Input;
                self.trace_woke_qpc = Some(vblank_guard::qpc_now());
            }
            self.paint_logged(took_signal);
        } else {
            self.deferred = true;
        }
    }

    fn sample_for_stretch(
        &mut self,
    ) -> (
        Option<snip_render::SwapSample>,
        Option<compositor_stats::DetailedCounts>,
    ) {
        #[cfg(test)]
        if let Some(pair) = self.stretch_samples.pop_front() {
            return pair;
        }
        self.pacer.check_monitor_changed(self.hwnd);
        self.pacer.ensure_nominal(self.hwnd);
        (
            self.target.as_ref().and_then(Target::swap_sample),
            compositor_stats::detailed_counts_for_target(self.pacer.target_key()),
        )
    }

    fn sample_for_recheck(&mut self) -> Option<compositor_stats::DetailedCounts> {
        #[cfg(test)]
        if let Some(sample) = self.recheck_samples.pop_front() {
            return sample;
        }
        self.pacer.check_monitor_changed(self.hwnd);
        self.pacer.ensure_nominal(self.hwnd);
        compositor_stats::detailed_counts_for_target(self.pacer.target_key())
    }

    fn sample_for_active_recheck(
        &mut self,
    ) -> (
        Option<snip_render::SwapSample>,
        Option<compositor_stats::DetailedCounts>,
    ) {
        #[cfg(test)]
        if let Some(sample) = self.recheck_samples.pop_front() {
            let swap = if sample.is_none() {
                self.target.as_ref().and_then(Target::swap_sample)
            } else {
                None
            };
            return (swap, sample);
        }
        self.pacer.check_monitor_changed(self.hwnd);
        self.pacer.ensure_nominal(self.hwnd);
        let comp = compositor_stats::detailed_counts_for_target(self.pacer.target_key());
        let swap = if comp.is_none() {
            self.target.as_ref().and_then(Target::swap_sample)
        } else {
            None
        };
        (swap, comp)
    }

    fn note_trace_input(&mut self) {
        if self.trace.is_none() {
            return;
        }
        let q = vblank_guard::qpc_now();
        self.trace_input_count = self.trace_input_count.saturating_add(1);
        if self.trace_first_input_qpc.is_none() {
            self.trace_first_input_qpc = Some(q);
        }
        self.trace_last_input_qpc = Some(q);
    }

    fn trace_kind_at(&self, now: Instant) -> EditorTraceKind {
        if self.markup.drags() {
            EditorTraceKind::Markup
        } else if self.pan_drag.is_some() {
            EditorTraceKind::Pan
        } else if self.crop_drag.is_some() {
            EditorTraceKind::Crop
        } else if self.wheeled || self.wheeling {
            EditorTraceKind::Wheel
        } else if self.zoom_gliding(now)
            || self.flyout_reveal().is_some()
            || self.flyout_motion.running(now)
            || self.flyout_looks.running(now)
            || self.row_motion.running(now)
            || self.row_looks.running(now)
            || self.spot_running(now)
            || self.frame_running(now)
            || self.crop_motion.running(now)
            || self.tip_motion.running(now)
            || self.zoom_chip_motion.running(now)
            || self.picker.as_ref().is_some_and(|k| k.motion.running(now))
            || self.magnifier_fade.running(now)
            || self.picker_leaving.is_some()
            || self.words_motion.running(now)
            || self.chips_motion.running(now)
            || self.chip_copies.running(now)
            || self.toast.is_some()
            || self.scan_glow.is_some()
            || self.question_moving(now)
        {
            EditorTraceKind::Anim
        } else {
            EditorTraceKind::Other
        }
    }

    /// Computes what changed since [`State::last`] and appends the touched window rectangles
    /// to [`State::parts`], those where the canvas changed to [`State::under`] too.
    fn collect_changes(&mut self) {
        if self.markup.place_caption_controls(self.view(), None) {
            self.hide_tooltip();
        }
        self.place_chips();
        self.sync_picker();
        self.mark_copied();
        let now = self.shown_now();
        let reach = self.px(SHADOW_REACH_DIP);
        // A flyout that appears (or replaces another kind) opens; one that goes fades out
        // over its acrylic, kept until it has. Its frames need their resources first, so
        // its opening starts after.
        let opened = match (&now.flyout, self.last.as_ref().map(|l| &l.flyout)) {
            (Some((_, kind)), Some(Some((_, before)))) => kind != before,
            (Some(_), _) => true,
            (None, _) => false,
        };
        if now.pinned_format.is_some() {
            if self.pinned_scene.is_none() && opened {
                self.pinned_scene = self.flyout_scene.take();
            }
        } else {
            self.pinned_scene = None;
        }
        if opened {
            // Any flyout or menu opening takes the toast's place (the Windows way).
            self.dismiss_toast();
            self.prepare_flyout();
        }
        let time = self.frame_now();
        self.flyout_motion
            .update_flyout(self.markup.flyout.as_ref(), time);
        // Only once it has begun to leave: one that had settled open was not moving before.
        if now.flyout.is_none() && !self.flyout_motion.running(time) {
            self.flyout_scene = None;
        }
        if let Some(last) = self.last.take() {
            if now.bar != last.bar {
                for b in [&now.bar, &last.bar].into_iter().flatten() {
                    self.parts.push(b.rect);
                }
            }
            if now.pinned_format != last.pinned_format {
                for f in [now.pinned_format, last.pinned_format]
                    .into_iter()
                    .flatten()
                {
                    self.parts.push(grow(f.rect, reach));
                }
            }
            if now.flyout != last.flyout {
                for (f, _) in [&now.flyout, &last.flyout].into_iter().flatten() {
                    self.parts.push(grow(f.rect, reach));
                }
            }
            if now.tooltip != last.tooltip {
                for t in [&now.tooltip, &last.tooltip].into_iter().flatten() {
                    self.parts.push(grow(t.rect, reach));
                }
            }
            if now.zoom_chip != last.zoom_chip {
                for t in [&now.zoom_chip, &last.zoom_chip].into_iter().flatten() {
                    self.parts.push(grow(t.rect, reach));
                }
            }
            if now.magnifier != last.magnifier {
                for m in [&now.magnifier, &last.magnifier].into_iter().flatten() {
                    self.parts.push(m.rect);
                }
            }
            if now.toast != last.toast {
                for c in [&now.toast, &last.toast].into_iter().flatten() {
                    self.parts.push(c.rect);
                }
            }
            if now.words != last.words {
                let changed = self.words_parts(last.words, now.words);
                self.under.extend(&changed);
                self.parts.extend(changed);
            }
            if now.chips != last.chips {
                for c in [&now.chips, &last.chips].into_iter().flatten() {
                    self.under.push(c.rect);
                    self.parts.push(c.rect);
                }
            }
            if now.picker != last.picker {
                for (k, _) in [&now.picker, &last.picker].into_iter().flatten() {
                    self.parts.push(k.rect);
                }
                // The picker's format menu opening takes the toast's place too.
                let menu = |s: &Option<(Print, bool)>| s.is_some_and(|(_, open)| open);
                if menu(&now.picker) && !menu(&last.picker) {
                    self.dismiss_toast();
                }
            }
            if now.crop != last.crop {
                let reach = crop_marks_reach(self.scale);
                match (now.crop, last.crop) {
                    // A crop moved: its marks and the dim between where it was and is.
                    (Some(a), Some(b)) => {
                        let bands = crop_bands(a, b, reach);
                        self.under.extend(bands);
                        self.parts.extend(bands);
                    }
                    // The crop tool on or off: the dim over the whole picture.
                    _ => {
                        let r = grow(outer_px(self.shown()), reach);
                        self.under.push(r);
                        self.parts.push(r);
                    }
                }
            }
        } else {
            self.whole = true;
        }
        self.last = Some(now);
        #[cfg(test)]
        {
            self.scheduled = (!self.whole).then(|| self.parts.clone());
        }
        let (view, canvas) = (self.view(), self.canvas());
        for d in self.markup.take_dirty_parts() {
            let r = view.to_target(RectF::from(d));
            if let Some(r) = r.intersect(&canvas) {
                self.under.push(r);
                self.parts.push(r);
            }
        }
        // A flyout made ready above shows all of this already.
        if opened && let Some(scene) = &mut self.flyout_scene {
            scene.seen = self.under.len();
        }
    }

    /// Before a frame: each panel's picture of the canvas under it is made again when it is
    /// out of date, the panel then painted again. Once a frame, however many changes came
    /// since the last; a change clear of a panel leaves its picture and its blur as they are.
    fn refresh_glass(&mut self) {
        let mut under = std::mem::take(&mut self.under);
        let reach = self.px(SHADOW_REACH_DIP);
        if self.acrylic {
            if let Some(rect) = self.markup.pinned_format().map(|f| f.rect) {
                let area = self.sample_area(rect);
                if self.canvas_scene_stale(area, self.pinned_scene.as_ref(), &under) {
                    self.pinned_scene = area.and_then(|r| self.flyout_sample(r));
                    self.parts.push(grow(rect, reach));
                }
            }
            if let Some(rect) = self.markup.flyout.as_ref().map(|f| f.rect)
                && self.canvas_scene_stale(self.scene_area(), self.flyout_scene.as_ref(), &under)
            {
                // While dragging a window edge, carry the existing blur
                // with the panel. Keep its old key for the final repaint.
                if self.sizing_origin().is_none() {
                    self.make_flyout_scene();
                }
                self.parts.push(grow(rect, reach));
            }
            if self.toast.is_some()
                && self.canvas_scene_stale(
                    self.toast_scene_area(),
                    self.toast_scene.as_ref(),
                    &under,
                )
            {
                self.make_toast_scene();
                if let Some(t) = self.toast_shown() {
                    self.parts.push(t.area());
                }
            }
            if self.canvas_scene_stale(self.picker_scene_area(), self.picker_scene.as_ref(), &under)
            {
                self.make_picker_scene();
                if let Some(r) = self.picker_area() {
                    self.parts.push(r);
                }
            }
        }
        under.clear();
        self.under = under;
        for scene in [
            &mut self.pinned_scene,
            &mut self.flyout_scene,
            &mut self.toast_scene,
            &mut self.picker_scene,
        ]
        .into_iter()
        .flatten()
        {
            scene.seen = 0;
        }
    }

    /// Whether the pointer or the wheel drives the picture: a markup drag (a stroke, a
    /// shape, the slider), the crop's or a pan's drag, a wheel message. Its frames then
    /// come on the swap chain's signal only ([`presents_now`]).
    fn driven(&self) -> bool {
        self.markup.drags() || self.crop_drag.is_some() || self.pan_drag.is_some() || self.wheeled
    }

    /// Paints the frame; after a graphics reset (seen here or by another window sharing
    /// the renderer), recovers and tries once more. A device lost again then gives this
    /// frame up (the next one recovers again), so recovery never calls itself.
    fn paint_logged(&mut self, took_signal: bool) {
        if let Err(e) = self.paint_now_with(took_signal) {
            warn!("editor: cannot paint: {e}");
            if self.needs_recovery()
                && self.recover()
                && let Err(e) = self.paint_now_with(false)
            {
                warn!("editor: cannot paint after the graphics reset; frame given up: {e}");
            }
        }
    }

    /// Whether the device is lost, or the swap chain and the picture are on one lost
    /// before (another window made the new device).
    fn needs_recovery(&self) -> bool {
        self.built_on != self.renderer.generation() || self.renderer.device_lost()
    }

    /// Makes the swap chain and the picture again after a graphics reset, to paint
    /// everything with, and the shared renderer's device first unless another window made
    /// it already. False when they cannot be made.
    fn recover(&mut self) -> bool {
        self.spot_cancel();
        // A failed attempt can itself make a new generation. Only a
        // new device already available at entry gets a fresh timer.
        let allow_timer = self
            .recover_after
            .is_none_or(|(_, failed)| failed != self.renderer.generation());
        if self.recover_after.is_some() && self.show {
            // SAFETY: our own window and timer, also when a new reset
            // or user activity got here before the timer message.
            let _ = unsafe { KillTimer(Some(self.hwnd), RECOVERY_TIMER) };
        }
        crate::app::rebuilding_device();
        self.target = None;
        self.image = None;
        self.picture_layer.get_mut().take();
        self.reset_samples();
        self.painted = None;
        self.shared_output = SharedOutput::default();
        // An automatic copy on the lost device never comes: the next step copies again.
        if self.drop_copy_back() {
            self.auto.not_copied();
        }
        let r = &self.renderer;
        let made = r.recover_if_lost().and_then(|_| {
            let t = r.for_paced_window(self.hwnd.0 as isize, true)?;
            let i = r.image_of(&self.picture)?;
            Ok((t, i))
        });
        match made {
            Ok((t, i)) => {
                self.recover_after = None;
                self.built_on = self.renderer.generation();
                self.pacer.reset_session();
                self.waitable_stale = false;
                self.frame_in_hand = false;
                self.target = Some(t);
                self.image = Some(i);
                self.whole = true;
                self.backdrop = snip_render::Backdrop::new(0.0);
                self.pinned_backdrop = snip_render::Backdrop::new(0.0);
                self.toast_backdrop = snip_render::Backdrop::new(0.0);
                self.picker_backdrop = snip_render::Backdrop::new(0.0);
                self.picker_ready = None;
                self.picker_scene = None;
                self.pinned_scene = None;
                self.make_flyout_scene();
                self.make_toast_scene();
                self.make_picker_scene();
                true
            }
            Err(e) => {
                warn!("editor: cannot recover from the graphics reset: {e}");
                self.recovery_failed(allow_timer);
                false
            }
        }
    }

    fn recovery_failed(&mut self, allow_timer: bool) {
        self.deferred = false;
        self.anim_boost = None;
        self.pacer.disarm_cooldown();
        // One automatic retry. On persistent failure let later activity
        // retry at most twice a second. Never loop while idle.
        let generation = self.renderer.generation();
        let delay = Duration::from_millis(u64::from(RECOVERY_DELAY_MS));
        self.recover_after = Some((self.frame_now() + delay, generation));
        if allow_timer && self.show && !self.closing && !self.closed {
            // SAFETY: this window is ours. Its destruction ends the timer.
            unsafe { SetTimer(Some(self.hwnd), RECOVERY_TIMER, RECOVERY_DELAY_MS, None) };
        }
    }

    /// Paints what waits ([`State::parts`], or everything) and presents it.
    fn paint_now(&mut self) -> Result<(), WinError> {
        self.paint_now_with(false)
    }

    /// Like [`State::paint_now`], recording whether this turn actually consumed a swap-chain
    /// waitable signal so unchanged ticks never bank a fictitious [`State::frame_in_hand`] credit.
    fn paint_now_with(&mut self, took_signal: bool) -> Result<(), WinError> {
        let immediate = std::mem::take(&mut self.present_immediate_next);
        let had_signal = signal_for_paint(took_signal, &mut self.frame_in_hand, || {
            self.target.as_mut().is_some_and(Target::frame_ready)
        });
        self.deferred = false;
        if std::mem::take(&mut self.schedule_pending) {
            self.collect_changes();
            if !self.whole && self.parts.is_empty() {
                // Keep the display's signal only if one was actually taken for this turn.
                self.frame_in_hand = had_signal;
                self.anim_boost = None;
                return Ok(());
            }
        }
        #[cfg(test)]
        {
            let (lose, tried) = &mut self.lose_paints;
            *tried += 1;
            if *lose > 0 {
                *lose -= 1;
                self.renderer.simulate_device_lost();
            }
        }
        if self.target.is_none() {
            return Ok(());
        }
        self.check_preview();
        let caption_tick = self.markup.step_caption(self.frame_now(), self.animations);
        if let Some((area, _)) = caption_tick {
            let r = self.view().to_target(RectF::from(area));
            self.under.push(r);
            self.parts.push(r);
        }
        self.refresh_glass();
        // Taken out while the frame paints (`self` is borrowed mutably meanwhile), put back
        // after.
        let Some(mut target) = self.target.take() else {
            return Ok(());
        };
        let mut merged = std::mem::take(&mut self.merged);
        let by_parts = !self.whole && target.can_present_parts();
        if by_parts {
            merge_into(&self.parts, &mut merged);
        }
        let parts = by_parts.then_some(merged.as_slice());
        // Parts all off the window present nothing (a last frame asked for with none): keep any
        // real signal that was taken for this turn.
        let size = target.size();
        let bounds = Rect {
            left: 0,
            top: 0,
            right: size.w as i32,
            bottom: size.h as i32,
        };
        let skipped_present = parts
            .as_ref()
            .is_some_and(|p| p.iter().all(|r| r.intersect(&bounds).is_none()));
        self.frame_in_hand = skipped_present && had_signal;
        let now = self.frame_now();
        self.frame_time = Some(now);
        let tracing = self.trace.is_some();
        let paint_start_qpc = tracing.then(vblank_guard::qpc_now);
        let trace_kind = tracing.then(|| self.trace_kind_at(now));
        let trace_trigger = std::mem::replace(&mut self.trace_trigger, EditorTrigger::Direct);
        let trace_woke_qpc = self.trace_woke_qpc.take();
        let trace_input_count = std::mem::take(&mut self.trace_input_count);
        let trace_first_input_qpc = self.trace_first_input_qpc.take();
        let trace_last_input_qpc = self.trace_last_input_qpc.take();
        if let Some(k) = &mut self.picker {
            k.motion.update(&k.bar, None, now);
        }
        self.tip_motion.update(self.tooltip.as_ref(), now);
        self.zoom_chip_motion.update(self.zoom_chip.as_ref(), now);
        self.update_question(now);
        if let Some(row) = self.markup.shown_toolbar() {
            if self.row_motion.showing() {
                self.row_motion.update(Some(row), now);
            } else {
                self.row_motion.show_at_once(row);
            }
            self.row_looks.update(row, now);
        }
        self.flyout_looks.update(self.markup.flyout.as_ref(), now);
        let chips = if self.chips_shown() {
            self.scan.chips.as_slice()
        } else {
            &[]
        };
        self.chip_copies.update_chips(chips, now);
        self.chips_motion.update(chips, now);
        let highlights = self.shown_highlights();
        self.words_motion.update(highlights.as_ref(), now);
        let painting = Instant::now();
        // A zoom gliding: this frame paints where it has got to; everything else keeps
        // where it lands.
        let gliding = self.zoom_gliding(now);
        let landed = (self.zoom, self.pan);
        if gliding {
            (self.zoom, self.pan) = self.shown_view_at(now);
        } else {
            self.zoom_glide = None;
        }
        // A zoom past a power of two needs every stroke shown made again: a few a frame once
        // it has settled.
        // (Never on a window that does not show: no frame follows there.)
        let factor = std::mem::replace(&mut self.painted_zoom, self.zoom.factor);
        let zooming = self.show && (self.wheeling || gliding || factor != self.zoom.factor);
        target.limit_ink(if zooming {
            Some(0)
        } else {
            self.ink_stands_in.then_some(INK_ONCE_SETTLED)
        });
        #[cfg(test)]
        let paint_t = Instant::now();
        self.sample_frame(now);
        let painted = self.paint_into(&mut target, parts);
        #[cfg(test)]
        let painted = if std::mem::take(&mut self.fail_paint) {
            Err(WinError::new("test: paint", -1))
        } else {
            painted
        };
        if painted.is_err() {
            // Spotlight's kept tiles may lack what this frame did not draw.
            self.picture_layer.get_mut().take();
        }
        self.finish_frame_paint();
        #[cfg(test)]
        let paint_ms = paint_t.elapsed().as_secs_f64() * 1000.0;
        (self.zoom, self.pan) = landed;
        #[cfg(test)]
        {
            self.presented = parts.map(<[Rect]>::to_vec);
        }
        let paint_done_qpc = tracing.then(vblank_guard::qpc_now);
        let sync_interval = u32::from(!immediate);
        let presented = painted.and_then(|()| match (parts, immediate) {
            (Some(p), true) => target.present_parts_immediate(p),
            (Some(p), false) => target.present_parts(p),
            (None, true) => target.present_immediate(),
            (None, false) => target.present(),
        });
        #[cfg(test)]
        self.frame_ms.push((
            paint_ms,
            paint_t.elapsed().as_secs_f64() * 1000.0 - paint_ms,
        ));
        let present_ts = if immediate || self.pacer.is_vrr_active() {
            self.pacer_now()
        } else {
            now
        };
        #[cfg(test)]
        let present_ts = self.pacer_clock.unwrap_or(present_ts);
        if presented.is_ok() && !skipped_present {
            if immediate {
                self.waitable_stale = true;
            }
            self.pacer.note_present(present_ts);
        }
        if let (Some(trace), Some(start_qpc), Ok(())) =
            (&mut self.trace, paint_start_qpc, &presented)
            && !skipped_present
        {
            let present_done_qpc = vblank_guard::qpc_now();
            let dirty_px = match parts {
                Some(p) => p
                    .iter()
                    .filter_map(|r| r.intersect(&bounds))
                    .map(|r| u64::from(r.width()) * u64::from(r.height()))
                    .sum(),
                None => u64::from(size.w) * u64::from(size.h),
            };
            let freq = vblank_guard::qpc_freq();
            trace.push(EditorTraceRow {
                window: 0,
                frame: 0,
                kind: trace_kind.unwrap_or(EditorTraceKind::Other),
                trigger: trace_trigger,
                input_count: trace_input_count,
                first_input_qpc: trace_first_input_qpc,
                last_input_qpc: trace_last_input_qpc,
                woke_qpc: trace_woke_qpc,
                paint_start_qpc: start_qpc,
                paint_done_qpc,
                present_done_qpc: Some(present_done_qpc),
                sync_interval: Some(sync_interval),
                present_id: target.last_present_count(),
                sample: target.swap_sample(),
                present_mode: target.presentation_mode(),
                dirty_px,
                comp_next_frame_qpc: target.compositor_next_frame_qpc(freq),
                comp: match self.pacer.target_key() {
                    Some(key) => compositor_stats::detailed_counts_for_target(Some(key)),
                    None => compositor_stats::detailed_counts_for_window(self.hwnd),
                },
            });
        }
        if self.picker.is_some()
            && let Some((opened, ready)) = self.picker_opened.take()
        {
            let frame = painting.elapsed();
            #[cfg(test)]
            {
                self.picker_first_frame = Some((frame, ready));
            }
            // Provisional: a debug build's or a loaded machine's numbers only hint.
            debug!(
                frame_us = frame.as_micros() as u64,
                since_click_us = opened.elapsed().as_micros() as u64,
                made_ahead = ready,
                "editor: colour picker's first frame"
            );
        }
        let canvas = self.canvas();
        let all_ink = parts.is_none_or(|p| p.iter().any(|r| r.intersect(&canvas) == Some(canvas)));
        if target.ink_stood_in() {
            self.ink_stands_in = true;
        } else if all_ink {
            self.ink_stands_in = false;
        }
        self.target = Some(target);
        self.merged = merged;
        self.parts.clear();
        self.whole = false;
        // The ink a zoom left as it was: more of it at the display's next frame. The wheel's
        // timer and a glide bring their own.
        if self.ink_stands_in && !self.wheeling && !gliding {
            self.parts.push(canvas);
            self.deferred = true;
        }
        if let Some((area, true)) = caption_tick {
            self.parts.push(self.view().to_target(RectF::from(area)));
            self.deferred = true;
        }
        // A flyout still opening: its area again at the display's next frame.
        if let (Some(f), Some(_)) = (&self.markup.flyout, self.flyout_reveal()) {
            let r = grow(f.rect, self.px(SHADOW_REACH_DIP));
            self.parts.push(r);
            self.deferred = true;
        }
        // The same for one that closed while it fades out; its acrylic goes after it.
        match self.flyout_motion.ghost(now) {
            Some((g, _)) => {
                self.parts.push(grow(g.rect, self.px(SHADOW_REACH_DIP)));
                self.deferred = true;
            }
            None if self.markup.flyout.is_none() => self.flyout_scene = None,
            None => {}
        }
        // The same for the picker's bar while it enters, a button blends or its menu opens
        // or closes.
        if let Some(area) = self.picker_area()
            && self.picker.as_ref().is_some_and(|k| k.motion.running(now))
        {
            self.parts.push(area);
            self.deferred = true;
        }
        // Include one last paint to remove the fading cells or land at full opacity.
        if self.magnifier_fade.running(now)
            && let Some(view) = self.magnifier_fade.view(self.magnifier.as_ref(), now)
        {
            self.parts.push(view.magnifier.area());
            self.deferred = true;
        }
        // The tooltip while it fades in or out.
        if self.tip_motion.running(now) {
            let reach = self.px(SHADOW_REACH_DIP);
            let ghost = self.tip_motion.ghost(now).map(|(t, _)| t.rect);
            for r in self
                .tooltip
                .as_ref()
                .map(|t| t.rect)
                .into_iter()
                .chain(ghost)
            {
                self.parts.push(grow(r, reach));
            }
            self.deferred = true;
        }
        // The zoom chip while it fades in or out.
        if self.zoom_chip_motion.running(now) {
            let reach = self.px(SHADOW_REACH_DIP);
            let ghost = self.zoom_chip_motion.ghost(now).map(|(t, _)| t.rect);
            for r in self
                .zoom_chip
                .as_ref()
                .map(|t| t.rect)
                .into_iter()
                .chain(ghost)
            {
                self.parts.push(grow(r, reach));
            }
            self.deferred = true;
        }
        // The command row while it turns into the crop bar or back, or a button blends.
        if (self.row_motion.running(now) || self.row_looks.running(now))
            && let Some(row) = self.markup.shown_toolbar()
        {
            self.parts.push(row.rect);
            self.deferred = true;
        }
        // The open flyout while a row, a swatch or a knob blends.
        if self.flyout_looks.running(now)
            && let Some(f) = &self.markup.flyout
        {
            self.parts.push(grow(
                self.flyout_looks.paint_bounds(f),
                self.px(SHADOW_REACH_DIP),
            ));
            self.deferred = true;
        }
        // The canvas while a zoom glides or the crop tool's marks and dim come or go, and
        // once more where they land. Round a crop of the whole picture with the view
        // still, no dim shows: its marks only.
        if self.spot_running(now) {
            self.spot_dirty();
            self.deferred = true;
        }
        if gliding || self.frame_running(now) || self.crop_motion.running(now) {
            match self.crop_painted(Some(now)) {
                Some((c, _))
                    if !gliding
                        && self.crop.or(self.crop_gone) == Some(self.full())
                        && self.markup.doc.crop().is_none() =>
                {
                    self.parts
                        .extend(crop_bands(c, c, crop_marks_reach(self.scale)));
                }
                _ => self.parts.push(self.canvas()),
            }
            self.deferred = true;
        }
        // And for the bar that went, while it fades out and slides up.
        if let Some(leaving) = self.picker_leaving.take() {
            match self.picker_ghost_area(&leaving, now) {
                Some(area) => {
                    self.parts.push(area);
                    self.deferred = true;
                    self.picker_leaving = Some(leaving);
                }
                None if self.picker.is_none() => self.picker_scene = None,
                None => {}
            }
        }
        // Scan text's highlights and chips while they fade in or out: round them only.
        if self.words_motion.running(now) {
            let ghost = self.words_motion.ghost(now).map(|(h, _)| h);
            let live = highlights.filter(|_| self.words_motion.live(now).is_some());
            for h in ghost.as_deref().into_iter().chain(live.as_ref()) {
                if let Some(r) = self.highlights_area(h) {
                    self.parts.push(r);
                }
            }
            self.deferred = true;
        }
        if self.chips_motion.running(now) {
            let reach = self.px(SHADOW_REACH_DIP);
            for (c, _) in self.chips_motion.ghosts(now) {
                self.parts.push(grow(c.rect, reach));
            }
            for c in &self.scan.chips {
                if self.chips_motion.live(c, now).is_some() {
                    self.parts.push(grow(c.rect, reach));
                }
            }
            self.deferred = true;
        }
        // The same for the chips while a copy button's glyph cross-fades.
        if self.chip_copies.running(now)
            && let Some(chips) = self.chips_print()
        {
            self.parts.push(chips.rect);
            self.deferred = true;
        }
        // The same for a toast that comes in or fades out.
        self.toast_frame();
        // Scan text's glow while it turns or fades out.
        self.scan_glow_frame(now);
        // The unsaved-changes question while it opens, fades out or a button blends: its
        // smoke darkens the whole window.
        if self.question_moving(now) {
            self.whole = true;
            self.deferred = true;
        }
        if self.deferred && self.show {
            if self.pacer.is_vrr_active() {
                if self.driven() {
                    // While a drag is still active under confirmed VRR, keep co-running
                    // button/hover fades on the drag cooldown timer rather than falling onto
                    // frame_waitable (which would interleave sync_interval = 1 mid-drag).
                    self.pacer.arm_drag_cooldown(present_ts);
                } else {
                    self.pacer.disarm_cooldown();
                    if self.press_boost.is_none() && self.anim_boost.is_none() {
                        self.anim_boost = snip_render::ClockBoost::start();
                    }
                }
            } else {
                self.pacer.disarm_cooldown();
                self.anim_boost = None;
            }
        } else {
            self.pacer.disarm_cooldown();
            self.anim_boost = None;
            if self.was_animating && self.pacer.is_vrr_active() {
                self.pacer
                    .note_burst_settled(compositor_stats::detailed_counts_for_target(
                        self.pacer.target_key(),
                    ));
            }
        }
        self.was_animating = self.deferred;
        self.frame_time = None;
        presented
    }

    /// How far the flyout showing is into its opening, `None` once open (or with none).
    fn flyout_reveal(&self) -> Option<f32> {
        self.flyout_appear().map(|a| a.opacity)
    }

    /// How the flyout showing looks while it opens: its opacity and its slide; `None` once
    /// open (or with none).
    fn flyout_appear(&self) -> Option<snip_render::Appear> {
        self.markup.flyout.as_ref()?;
        self.flyout_motion.live(self.frame_now())
    }

    /// The area under the open flyout its acrylic reads: the flyout grown by the blur's
    /// reach (three standard deviations), inside the window.
    fn scene_area(&self) -> Option<Rect> {
        self.sample_area(self.markup.flyout.as_ref()?.rect)
    }

    fn sample_area(&self, rect: Rect) -> Option<Rect> {
        let client = Rect {
            left: 0,
            top: 0,
            right: self.client.w as i32,
            bottom: self.client.h as i32,
        };
        grow(rect, self.px(ACRYLIC_REACH_DIP)).intersect(&client)
    }

    fn sizing_origin(&self) -> Option<Point> {
        if !self.sizing || self.frame_area() == self.canvas() {
            return None;
        }
        let scene = self.flyout_scene.as_ref()?;
        let area = self.scene_area()?;
        (scene.area().size() == area.size() && scene.origin.x != area.left).then_some(Point {
            x: area.left,
            y: area.top,
        })
    }

    /// Paints what the window shows under the open flyout (and round it, by the blur's reach),
    /// for its acrylic. None without acrylic.
    fn make_flyout_scene(&mut self) {
        self.flyout_scene = None;
        if !self.acrylic {
            return;
        }
        let area = self.scene_area().or_else(|| {
            // A reset can arrive between closing a flyout and its last frame.
            let (closing, _) = self.flyout_motion.ghost(self.frame_now())?;
            self.sample_area(closing.rect)
        });
        self.flyout_scene = area.and_then(|r| self.flyout_sample(r));
    }

    fn flyout_sample(&self, area: Rect) -> Option<FlyoutScene> {
        #[cfg(test)]
        self.flyout_scenes.set(self.flyout_scenes.get() + 1);
        match self.scene_under(area) {
            Ok(target) => Some(FlyoutScene {
                target,
                origin: Point {
                    x: area.left,
                    y: area.top,
                },
                key: self.canvas_key(area),
                seen: self.under.len(),
            }),
            Err(e) => {
                warn!("editor: cannot paint under the flyout: {e}");
                None
            }
        }
    }

    /// Paints what the window shows in `area` under its panels (the canvas, on Mica's base
    /// colour) off-screen.
    fn scene_under(&self, area: Rect) -> Result<Target, WinError> {
        let mut target = self.renderer.offscreen(area.size())?;
        {
            let mut p = target.begin()?;
            p.translate(-area.left as f32, -area.top as f32, |p| {
                let base = snip_render::window::mica_base(self.dark);
                p.fill_rect(RectF::from(area), base);
                // As it is once the highlights and chips have faded in or out.
                self.paint_canvas_layer(p, None, Some(area), None);
            });
            p.finish()?;
        }
        Ok(target)
    }

    /// Makes what the flyout's frames need (what lies under it, its blurred backdrop and
    /// its shadow, in [`State::backdrop`]) before its first frame, painting nothing.
    fn prepare_flyout(&mut self) {
        self.make_flyout_scene();
        let Some(f) = self.markup.flyout.clone() else {
            return;
        };
        let scene = self
            .flyout_scene
            .as_ref()
            .map(|s| (s.target.as_image(), s.origin));
        let Some(target) = self.target.as_mut() else {
            return;
        };
        let nowhere = RectF {
            left: 0.0,
            top: 0.0,
            right: 0.0,
            bottom: 0.0,
        };
        let (dark, accent) = (self.dark, self.accent);
        let backdrop = &self.backdrop;
        let behind = scene.as_ref().map(|(image, origin)| Behind {
            image,
            origin: *origin,
        });
        let prepared = target.begin().and_then(|mut p| {
            p.clip(nowhere, |p| {
                paint_flyout_with(
                    p,
                    &f,
                    dark,
                    accent,
                    None,
                    &Motion::SETTLED,
                    backdrop,
                    behind,
                );
            });
            p.finish()
        });
        if let Err(e) = prepared {
            warn!("editor: cannot prepare the flyout: {e}");
        }
    }

    /// Paints `parts` (window pixels; all of it with `None`) into `target`.
    fn paint_into(&self, target: &mut Target, parts: Option<&[Rect]>) -> Result<(), WinError> {
        let client = Rect {
            left: 0,
            top: 0,
            right: self.client.w as i32,
            bottom: self.client.h as i32,
        };
        let areas: Vec<Rect> = match parts {
            Some(p) => p.iter().filter_map(|r| r.intersect(&client)).collect(),
            None => vec![client],
        };
        let now = self.frame_now();
        let frame = CanvasFrame {
            now,
            objects: paint_list(
                &self.markup.doc,
                self.markup.tools.in_progress(),
                self.markup.tools.hidden(),
            ),
            highlights: self.shown_highlights(),
            fades: self.chip_copies.fades(now),
        };
        let mut p = target.begin()?;
        for area in areas {
            p.clip(RectF::from(area), |p| {
                p.clear([0, 0, 0, 0]);
                self.paint_scene(p, area, &frame);
            });
        }
        p.finish()
    }

    fn paint_scene(&self, p: &mut Painter<'_>, area: Rect, frame: &CanvasFrame<'_>) {
        let now = frame.now;
        if snip_render::window::frame_paints_base(self.mica) {
            let base = snip_render::window::mica_base(self.dark);
            p.fill_rect(RectF::from(area), base);
        }
        let canvas = self.canvas();
        let reach = dip_to_px(SHADOW_REACH_DIP, self.scale);
        if area.intersect(&canvas).is_some() {
            self.paint_canvas_layer(p, Some(now), Some(area), Some(frame));
            // Scan text's glow round the picture while it reads.
            p.clip(RectF::from(canvas), |p| {
                self.paint_scan_glow(p, now);
            });
            // A message's toast over the canvas, under the command row: it comes out from under
            // the row.
            if let Some(t) = self.toast_shown()
                && area.intersect(&t.area()).is_some()
            {
                let scene = self
                    .toast_scene
                    .as_ref()
                    .map(|s| (s.target.as_image(), s.origin));
                let behind = scene.as_ref().map(|(image, origin)| Behind {
                    image,
                    origin: *origin,
                });
                p.clip(RectF::from(canvas), |p| {
                    paint_bar_toast(p, &t, self.dark, &self.toast_backdrop, behind);
                });
            }
        }
        if let Some(bar) = self.markup.shown_toolbar()
            && area.intersect(&bar.rect).is_some()
        {
            // Turning into the crop bar or back: the old buttons blend into the new, inside
            // the row.
            p.clip(RectF::from(bar.rect), |p| {
                if let Some((ghost, a)) = self.row_motion.ghost(now) {
                    bar_appearing(p, ghost.scale_percent, Some(a.into()), |p| {
                        let settled = &Motion::SETTLED;
                        paint_command_row(p, &ghost, self.dark, self.accent, None, settled);
                    });
                }
                let entering = self.row_motion.live(now).map(Into::into);
                let looks = self.row_looks.motion(now);
                bar_appearing(p, bar.scale_percent, entering, |p| {
                    let (dark, accent) = (self.dark, self.accent);
                    paint_command_row(p, bar, dark, accent, self.row_focus, &looks);
                });
            });
        }
        // The colour picker's bar that went, fading out and sliding up over its acrylic.
        if let Some((ghost, e)) = self.picker_leaving.as_ref().and_then(|m| m.bar_ghost(now))
            && area.intersect(&grow(ghost.rect, reach)).is_some()
        {
            let scene = self
                .picker_scene
                .as_ref()
                .filter(|_| self.picker.is_none())
                .map(|s| (s.target.as_image(), s.origin));
            let behind = scene.as_ref().map(|(image, origin)| Behind {
                image,
                origin: *origin,
            });
            let motion = Motion {
                bar_entrance: Some(e),
                ..Motion::SETTLED
            };
            paint_bar_with(
                p,
                &ghost,
                self.dark,
                self.accent,
                None,
                &motion,
                &self.picker_backdrop,
                behind,
            );
        }
        // The colour picker's bar over the canvas and its toast, under the flyouts.
        if let Some(k) = &self.picker
            && (area.intersect(&grow(k.bar.rect, reach)).is_some()
                || (k.bar.menu_open() && area.intersect(&grow(k.bar.menu.rect, reach)).is_some()))
        {
            let scene = self
                .picker_scene
                .as_ref()
                .map(|s| (s.target.as_image(), s.origin));
            let behind = scene.as_ref().map(|(image, origin)| Behind {
                image,
                origin: *origin,
            });
            paint_bar_with(
                p,
                &k.bar,
                self.dark,
                self.accent,
                k.focus,
                &k.motion.motion(now),
                &self.picker_backdrop,
                behind,
            );
        }
        self.paint_over_canvas(p, area);
    }

    /// The canvas with the picture, its drawing, the selected shape's frame and the crop:
    /// what the flyouts' acrylic shows blurred. Scan text's highlights and chips as they
    /// fade in and out at `at`; settled with `None` (for the acrylic's picture).
    fn paint_canvas_layer(
        &self,
        p: &mut Painter<'_>,
        at: Option<Instant>,
        area: Option<Rect>,
        frame: Option<&CanvasFrame<'_>>,
    ) {
        let words_ghost = at
            .and_then(|now| self.words_motion.ghost(now))
            .map(|(h, a)| (h, a.opacity));
        let words_fade = at
            .and_then(|now| self.words_motion.live(now))
            .map(|a| a.opacity);
        let canvas = self.canvas();
        let framing = self.frame_position(at);
        let view = self.view();
        let crop = self.crop_painted(at);
        // While the crop tool comes on or goes round a crop applied before, the part kept
        // shows as at rest and the rest of the picture round it fades in or out with the
        // dim, at this opacity.
        let kept = self.markup.doc.crop().unwrap_or_else(|| self.full());
        let around = crop
            .and_then(|(_, look)| look)
            .filter(|_| kept != self.full())
            .map(|look| look.dim);
        let (part, shown) = match around {
            Some(_) => (kept, self.on_screen(kept)),
            None => (
                self.visible(),
                framing.map_or_else(|| self.shown(), |pos| pos.sheet),
            ),
        };
        let shown_px = outer_px(shown);
        let fade = around.unwrap_or(0.0);
        paint_canvas_faded(p, canvas, shown_px, 1.0 - fade, self.dark, self.scale);
        let spot_time = at.unwrap_or_else(|| self.frame_now());
        // While the rest fades round the part kept, both are drawn from the whole picture's.
        let (whole, whole_shown) = match around {
            Some(_) => (self.full(), self.on_screen(self.full())),
            None => (part, framing.map_or(shown, |pos| pos.picture)),
        };
        let spot = self.spot_layer(p, whole, whole_shown, spot_time);
        let owned_list;
        let list = match frame {
            Some(f) => &f.objects,
            None => {
                owned_list = paint_list(
                    &self.markup.doc,
                    self.markup.tools.in_progress(),
                    self.markup.tools.hidden(),
                );
                &owned_list
            }
        };
        // Where the picture shows whole though a crop is applied, so do its filters.
        let uncropped = (kept != self.full() && crop.is_some()).then(|| list.uncropped());
        let whole_list = uncropped.as_ref().unwrap_or(list);
        let list = if part == self.full() {
            whole_list
        } else {
            list
        };
        let backing = self.image.as_ref().map(|image| Backing {
            image,
            origin: Point::default(),
        });
        let prepare = |p: &mut Painter<'_>, list: &PaintList<'_>, shown: RectF| {
            let mut filters = snip_render::PreparedFilters::default();
            p.clip(shown, |p| {
                filters = list.prepare_filters(p, backing.as_ref(), view)
            });
            filters
        };
        let paint_part = |p: &mut Painter<'_>,
                          list: &PaintList<'_>,
                          part: Rect,
                          shown: RectF,
                          filters: snip_render::PreparedFilters| {
            if let Some(image) = &self.image {
                // A wheel burst, or a zoom gliding: the quick interpolation until it settles
                // (a panel's glass shows where the zoom lands from its start).
                if spot {
                    self.draw_spot(p, image, part, shown, spot_time);
                } else if self.wheeling || (at.is_some() && self.zoom_glide.is_some()) {
                    p.bitmap_quick(image, part, shown);
                } else {
                    p.bitmap(image, part, shown);
                }
                p.clip(shown, |p| {
                    // Scan text's highlights lie on the picture, under the drawing; those
                    // that went fade out under those shown.
                    if let Some((g, opacity)) = &words_ghost {
                        let place = self.words_view(g.origin);
                        paint_text_layer_faded(p, g, place, self.accent, *opacity);
                    }
                    let owned_highlights;
                    let highlights = match frame {
                        Some(f) => f.highlights.as_ref(),
                        None => {
                            owned_highlights = self.shown_highlights();
                            owned_highlights.as_ref()
                        }
                    };
                    if let Some(h) = highlights {
                        let place = self.words_view(h.origin);
                        let opacity = words_fade.unwrap_or(1.0);
                        paint_text_layer_faded(p, h, place, self.accent, opacity);
                    }
                    let cull = area.and_then(|a| a.intersect(&canvas)).map(|vis| {
                        let tl = view.to_picture(PointF {
                            x: (vis.left - 1) as f32,
                            y: (vis.top - 1) as f32,
                        });
                        let br = view.to_picture(PointF {
                            x: (vis.right + 1) as f32,
                            y: (vis.bottom + 1) as f32,
                        });
                        RectF {
                            left: tl.x.min(br.x),
                            top: tl.y.min(br.y),
                            right: tl.x.max(br.x),
                            bottom: tl.y.max(br.y),
                        }
                    });
                    let frame = self.markup.caption_frame();
                    filters.paint(
                        p,
                        backing.as_ref(),
                        list,
                        view,
                        cull,
                        self.accent,
                        self.dark,
                        frame.map_or(1., |(_, a)| a),
                    );
                    if let Some((geometry, opacity)) = frame
                        && !self.markup.editing_label()
                    {
                        snip_render::paint_caption_frame(
                            p,
                            geometry,
                            view,
                            self.accent,
                            self.dark,
                            opacity,
                        );
                    }
                });
            }
        };
        p.clip(RectF::from(self.picture_area()), |p| {
            if let Some(pos) = framing {
                p.clip(pos.sheet, |p| {
                    self.paint_paper(p, pos, at);
                    if pos.radius > 0. {
                        let filters = prepare(p, list, pos.picture);
                        p.clip_round_rect(pos.picture, pos.radius, |p| {
                            paint_part(p, list, part, pos.picture, filters)
                        });
                    } else {
                        paint_part(p, list, part, pos.picture, Default::default());
                    }
                });
            } else {
                paint_part(p, list, part, shown, Default::default());
            }
            self.spot_outline(p, spot_time);
            let edge = framing.map_or_else(|| RectF::from(shown_px), |pos| pos.sheet);
            paint_picture_edge_faded(p, edge, 1.0 - fade, self.dark, self.scale);
            // The whole picture round the part kept, dimmed, with its own shadow and edge:
            // one layer at the fade's opacity, so that over the part kept only the dim
            // changes.
            if let (Some(k), Some((c, _))) = (around, crop)
                && k > 0.0
            {
                let full = self.full();
                let (whole, whole_px) = (self.on_screen(full), outer_px(self.on_screen(full)));
                let bounds = grow(whole_px, self.px(PICTURE_SHADOW_REACH_DIP));
                let dim_only = CropLook {
                    dim: 1.0,
                    grow: 0.0,
                    marks: 0.0,
                };
                let filters = prepare(p, whole_list, whole);
                p.opacity_within(RectF::from(bounds), k, |p| {
                    paint_picture_shadow(p, canvas, whole_px, 1.0, self.dark, self.scale);
                    paint_part(p, whole_list, full, whole, filters);
                    paint_picture_edge_faded(p, whole_px, 1.0, self.dark, self.scale);
                    paint_crop_with(p, whole_px, c, self.scale, dim_only);
                });
            }
            if let Some(o) = self.markup.selected_object() {
                paint_selection_frame(p, o, view, self.accent, self.markup.tools.handle_scale());
            }
            if let Some((c, look)) = crop {
                let look = look.unwrap_or(CropLook::IN);
                // Round a crop applied before, the dim came with the layer above.
                let look = match around {
                    Some(_) => CropLook { dim: 0.0, ..look },
                    None => look,
                };
                paint_crop_with(p, shown_px, c, self.scale, look);
            }
            let owned_fades;
            let fades: &[CopyFade] = match frame {
                Some(f) => &f.fades,
                None => {
                    owned_fades = self.chip_copies.fades(at.unwrap_or_else(Instant::now));
                    &owned_fades
                }
            };
            // Chips that went fade out, under those shown, which fade in: each in a layer
            // while it fades, opaque once in.
            let chip = |p: &mut Painter<'_>, c: &Chip, hovered: Option<ControlId>| {
                let (dark, accent) = (self.dark, self.accent);
                paint_chip_with(p, c, hovered, dark, accent, &self.backdrop, None, fades);
            };
            // Each layer no larger than its chip paints (`chip_layer`), not the canvas.
            let reach = self.px(SHADOW_REACH_DIP);
            if let Some(now) = at {
                for (c, opacity) in self.chips_motion.ghosts(now) {
                    p.opacity_within(chip_layer(&c, reach), opacity, |p| chip(p, &c, None));
                }
            }
            for c in self.shown_chips() {
                let hovered = self.scan.shared.chip_hover;
                match at.and_then(|now| self.chips_motion.live(c, now)) {
                    Some(o) if o <= 0.0 => {}
                    Some(o) if o < 1.0 => {
                        p.opacity_within(chip_layer(c, reach), o, |p| chip(p, c, hovered));
                    }
                    _ => chip(p, c, hovered),
                }
            }
        });
    }

    /// The open flyout, the magnifier and the tooltip, over everything, culled against `area`.
    fn paint_over_canvas(&self, p: &mut Painter<'_>, area: Rect) {
        let reach = dip_to_px(SHADOW_REACH_DIP, self.scale);
        if let Some(strip) = self.markup.pinned_format()
            && area.intersect(&grow(strip.rect, reach)).is_some()
        {
            let scene = self
                .pinned_scene
                .as_ref()
                .map(|s| (s.target.as_image(), s.origin));
            let behind = scene.as_ref().map(|(image, origin)| Behind {
                image,
                origin: *origin,
            });
            paint_flyout_with(
                p,
                strip,
                self.dark,
                self.accent,
                None,
                &Motion::SETTLED,
                &self.pinned_backdrop,
                behind,
            );
        }
        // A flyout that closed fades out and slides back, over its acrylic while no other
        // flyout has taken it.
        if let Some((g, t)) = self.flyout_motion.ghost(self.frame_now())
            && area.intersect(&grow(g.rect, reach)).is_some()
        {
            let scene = self
                .flyout_scene
                .as_ref()
                .filter(|_| self.markup.flyout.is_none())
                .map(|s| (s.target.as_image(), s.origin));
            let behind = scene.as_ref().map(|(image, origin)| Behind {
                image,
                origin: *origin,
            });
            paint_flyout_with(
                p,
                &g,
                self.dark,
                self.accent,
                None,
                &Motion::flyout_appearing(t),
                &self.backdrop,
                behind,
            );
        }
        if let Some(f) = &self.markup.flyout
            && area
                .intersect(&grow(self.flyout_looks.paint_bounds(f), reach))
                .is_some()
        {
            let mut motion = match self.flyout_appear() {
                Some(a) => Motion::flyout_appearing(a),
                None => Motion::SETTLED,
            };
            self.flyout_looks.add_to(&mut motion, self.frame_now());
            let scene = self.flyout_scene.as_ref().map(|s| {
                (
                    s.target.as_image(),
                    self.sizing_origin().unwrap_or(s.origin),
                )
            });
            let behind = scene.as_ref().map(|(image, origin)| Behind {
                image,
                origin: *origin,
            });
            let narrow = self.panel_during_resize(f);
            paint_flyout_with(
                p,
                narrow.as_ref().unwrap_or(f),
                self.dark,
                self.accent,
                self.flyout_focus,
                &motion,
                &self.backdrop,
                behind,
            );
        }
        let now = self.frame_now();
        if let Some(view) = self.magnifier_fade.view(self.magnifier.as_ref(), now)
            && area.intersect(&view.magnifier.area()).is_some()
        {
            view.paint(p, None, self.dark, &self.backdrop);
        }
        if let Some((t, a)) = self.tip_motion.ghost(now)
            && area.intersect(&grow(t.rect, reach)).is_some()
        {
            paint_tooltip_with(p, &t, self.dark, self.scale, a.opacity, &self.backdrop);
        }
        if let Some(t) = &self.tooltip
            && area.intersect(&grow(t.rect, reach)).is_some()
        {
            let opacity = self.tip_motion.live(now).map_or(1.0, |a| a.opacity);
            paint_tooltip_with(p, t, self.dark, self.scale, opacity, &self.backdrop);
        }
        if let Some((t, a)) = self.zoom_chip_motion.ghost(now)
            && area.intersect(&grow(t.rect, reach)).is_some()
        {
            paint_tooltip_tabular(p, &t, self.dark, self.scale, a.opacity, &self.backdrop);
        }
        if let Some(t) = &self.zoom_chip
            && area.intersect(&grow(t.rect, reach)).is_some()
        {
            let opacity = self.zoom_chip_motion.live(now).map_or(1.0, |a| a.opacity);
            paint_tooltip_tabular(p, t, self.dark, self.scale, opacity, &self.backdrop);
        }
        self.paint_question(p, now);
    }
}

/// Whether `p` is on `bar` or its open menu.
fn over_bar(bar: &Bar, p: Point) -> bool {
    bar.rect.contains(p) || (bar.menu_open() && bar.menu.rect.contains(p))
}

/// Whether a frame changed by input presents now: always on a window never shown (tests);
/// while the pointer or the wheel drives the picture (`driven`), never, so the frame signal
/// is left for the loop's wait and the frame comes there, once per refresh with all the
/// input handled before it (a move that took the signal only to find the display busy
/// left that refresh without a frame, as on the overlay before it was fixed there); otherwise
/// when the display can take one (`ready`, which takes the signal).
fn presents_now(show: bool, driven: bool, ready: impl FnOnce() -> bool) -> bool {
    !show || (!driven && ready())
}

/// Every paint that bypassed the wait takes any available signal, even the first paint
/// before showing the window. Leaving that one for the next input can put a whole stroke
/// one refresh behind. A signal kept from a skipped paint still counts if none is ready.
fn signal_for_paint(took_signal: bool, in_hand: &mut bool, ready: impl FnOnce() -> bool) -> bool {
    let kept = std::mem::take(in_hand);
    took_signal || ready() || kept
}

/// Per-frame canvas data hoisted once before painting multiple dirty rectangles.
struct CanvasFrame<'a> {
    now: Instant,
    objects: PaintList<'a>,
    highlights: Option<Highlights>,
    fades: Vec<CopyFade>,
}

/// The resize cursor of a crop handle.
fn cursor_of(h: Handle) -> PCWSTR {
    match h {
        Handle::NW | Handle::SE => IDC_SIZENWSE,
        Handle::NE | Handle::SW => IDC_SIZENESW,
        Handle::N | Handle::S => IDC_SIZENS,
        Handle::E | Handle::W => IDC_SIZEWE,
        Handle::Body => IDC_SIZEALL,
    }
}

/// Cached shared system cursor handle for `shape` (`IDC_*`), loaded once per process so
/// `WM_SETCURSOR` on 1-8 kHz mice never repeats `LoadCursorW`.
fn cached_system_cursor(shape: PCWSTR) -> Option<HCURSOR> {
    const IDS: [PCWSTR; 7] = [
        IDC_ARROW,
        IDC_IBEAM,
        IDC_SIZEALL,
        IDC_SIZENESW,
        IDC_SIZENS,
        IDC_SIZENWSE,
        IDC_SIZEWE,
    ];
    static CACHE: OnceLock<[isize; 7]> = OnceLock::new();
    let handles = CACHE.get_or_init(|| {
        // SAFETY: shared system cursors; plain calls; handles live for the process.
        IDS.map(|id| unsafe { LoadCursorW(None, id) }.map_or(0, |h| h.0 as isize))
    });
    if let Some(i) = IDS.iter().position(|id| id.0 == shape.0) {
        let raw = handles[i];
        return (raw != 0).then_some(HCURSOR(raw as *mut core::ffi::c_void));
    }
    // SAFETY: a system cursor; plain call.
    unsafe { LoadCursorW(None, shape) }.ok()
}

fn copy_image_now(input: SaveInput, ticket: ClipTicket, done: crate::app::CopyDone) {
    match input {
        SaveInput::Ready(pixels) => {
            snip_output::copy_image_timed(pixels, ticket, move |r, _| done(r));
        }
        SaveInput::Rows(rows) => {
            snip_output::copy_rows_timed(rows, ticket, move |r, _| done(r));
        }
        // This arm runs on the row-copy worker, before clipboard placement.
        SaveInput::Framed(output) => match output.pixels() {
            Some(pixels) => {
                snip_output::copy_image_timed(pixels, ticket, move |r, _| done(r));
            }
            None => done(Err(WinError::new(
                "could not compose the frame",
                windows::Win32::Foundation::E_FAIL.0,
            )
            .into())),
        },
    }
}

/// What to repaint round a crop rectangle that moves from `a` to `b` (window pixels), its
/// marks reaching `reach` either way: four bands along its edges, from where each edge was
/// to where it is, that hold both rectangles' marks and the dim that changes between them.
/// They only touch, so [`merge`] keeps them apart (one that shrank to nothing is dropped).
fn crop_bands(a: Rect, b: Rect, reach: i32) -> [Rect; 4] {
    let span = |p: i32, q: i32| (p.min(q) - reach, p.max(q) + reach);
    let (left, right) = (span(a.left, b.left), span(a.right, b.right));
    let (top, bottom) = (span(a.top, b.top), span(a.bottom, b.bottom));
    let across = |(t, b): (i32, i32)| Rect {
        left: left.0,
        top: t,
        right: right.1,
        bottom: b,
    };
    let down = |(l, r): (i32, i32)| Rect {
        left: l,
        top: top.1,
        right: r,
        bottom: bottom.0,
    };
    [across(top), across(bottom), down(left), down(right)]
}

/// `parts` with overlapping ones joined, at most eight (more are one bounding box), into
/// `out` (cleared first, its room kept).
fn merge_into(parts: &[Rect], out: &mut Vec<Rect>) {
    out.clear();
    for r in parts.iter().filter(|r| !r.is_empty()) {
        let mut r = *r;
        while let Some(i) = out.iter().position(|o| o.intersect(&r).is_some()) {
            r = r.union(&out.swap_remove(i));
        }
        out.push(r);
    }
    if out.len() > 8 {
        let all = out.iter().skip(1).fold(out[0], |a, b| a.union(b));
        out.clear();
        out.push(all);
    }
}

/// Every editor save replaces the open file or the one chosen in Save as.
fn write_over(b: &SaveInput, request: &Replacement, format: ImageFormat) -> SaveOutcome {
    match b {
        SaveInput::Ready(pixels) => {
            request.write(&snip_output::encode_for_file(pixels, format), format)
        }
        SaveInput::Rows(rows) => rows.write(request, format),
        SaveInput::Framed(output) => match output.pixels() {
            Some(pixels) => request.write(&snip_output::encode_for_file(&pixels, format), format),
            None => request.write(&[], format),
        },
    }
}

#[cfg(test)]
mod tests {
    /// `status` as the toast says it: without its full stop.
    fn as_toast(status: &str) -> String {
        status.strip_suffix('.').unwrap_or(status).to_owned()
    }

    use super::*;
    use crate::win_input::hold_keys_for_tests;
    use snip_ocr::QrHit;
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, SendMessageW};

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn while_input_drives_the_picture_it_never_takes_the_frame_signal() {
        // A drag or the wheel leaves the signal to the loop.
        let asked = std::cell::Cell::new(false);
        let ready = || {
            asked.set(true);
            true
        };
        assert!(!presents_now(true, true, ready));
        assert!(!asked.get());
        assert!(presents_now(true, false, || true));
        assert!(!presents_now(true, false, || false));
        // A window never shown paints at once.
        assert!(presents_now(false, true, || false));
    }

    #[test]
    fn the_first_paint_cannot_leave_its_signal_for_the_next_input() {
        let available = Cell::new(true);
        let ready = || available.replace(false);
        let mut in_hand = false;
        // The pre-show paint runs directly. Showing the window asks for another frame.
        let first = signal_for_paint(false, &mut in_hand, ready);
        assert!(
            !presents_now(true, false, ready),
            "two presents before the first frame retired"
        );
        assert!(first);

        available.set(true);
        assert!(presents_now(true, false, ready));
        assert!(signal_for_paint(true, &mut in_hand, || panic!(
            "already taken"
        )));
        assert!(!presents_now(true, false, ready));
    }

    #[test]
    fn a_direct_paint_keeps_only_a_real_signal_if_it_skips_presenting() {
        let mut in_hand = false;
        assert!(!signal_for_paint(false, &mut in_hand, || false));
        in_hand = true;
        assert!(signal_for_paint(false, &mut in_hand, || false));
        assert!(!in_hand);
        let available = Cell::new(true);
        in_hand = true;
        assert!(signal_for_paint(false, &mut in_hand, || available.replace(false)));
        assert!(!available.get());
        assert!(!in_hand);
    }

    #[test]
    fn overlapping_parts_are_joined() {
        let parts = [
            rect(0, 0, 10, 10),
            rect(5, 5, 20, 20),
            rect(100, 100, 110, 110),
        ];
        let mut m = Vec::new();
        merge_into(&parts, &mut m);
        m.sort_by_key(|r| r.left);
        assert_eq!(m, [rect(0, 0, 20, 20), rect(100, 100, 110, 110)]);
    }

    #[test]
    fn many_parts_become_one() {
        let parts: Vec<Rect> = (0..12).map(|i| rect(i * 20, 0, i * 20 + 10, 10)).collect();
        let mut m = vec![rect(1, 1, 2, 2)];
        merge_into(&parts, &mut m);
        assert_eq!(m, [rect(0, 0, 230, 10)]);
    }

    /// A frame painted by parts merges them into the window's own list: after the first,
    /// a stroke's frames allocate no list.
    #[test]
    fn frames_by_parts_reuse_the_merged_list() {
        let e = editor_with_text(Arc::new(Bitmap::new(Size { w: 200, h: 100 })));
        let mut s = e.state.borrow_mut();
        s.paint_now().unwrap();
        let frame = |s: &mut State, parts: &[Rect]| {
            s.parts.extend_from_slice(parts);
            s.presented = None;
            s.paint_now().unwrap();
            (s.merged.as_ptr(), s.merged.capacity())
        };
        let first = frame(&mut s, &[rect(0, 0, 10, 10), rect(5, 5, 20, 20)]);
        assert_eq!(s.presented.as_deref(), Some(&[rect(0, 0, 20, 20)][..]));
        for k in 1..=5 {
            let at = 20 * k;
            let again = frame(
                &mut s,
                &[rect(at, 0, at + 10, 10), rect(at + 5, 5, at + 20, 20)],
            );
            assert_eq!(again, first, "frame {k} made a new list");
            assert_eq!(
                s.presented.as_deref(),
                Some(&[rect(at, 0, at + 20, 20)][..])
            );
        }
    }

    /// A zoom past a power of two makes no stroke again while it moves; once it settles,
    /// frames follow that make a few each until all are made for the new zoom.
    #[test]
    fn strokes_are_made_for_a_new_zoom_a_few_a_frame_once_it_settles() {
        let e = animated_editor_with_text(false);
        let (mine, at) = {
            let mut s = e.state.borrow_mut();
            for k in 0..30 {
                let points = (0..100)
                    .map(|i| PointF {
                        x: 500.0 + i as f32,
                        y: 300.0 + k as f32 * 5.0 + 6.0 * (i as f32 * 0.1).sin(),
                    })
                    .collect::<Vec<_>>();
                s.markup
                    .doc
                    .add(snip_draw::Object::Stroke(snip_draw::Stroke {
                        points: points.into(),
                        color: snip_draw::Color {
                            r: 255,
                            g: 0,
                            b: 0,
                            a: 255,
                        },
                        width: 4.0,
                        highlighter: false,
                    }));
            }
            s.whole = true;
            s.paint_now().unwrap();
            s.show = true;
            let c = s.canvas();
            let mut at = POINT {
                x: (c.left + c.right) / 2,
                y: (c.top + c.bottom) / 2,
            };
            // SAFETY: our own window; `at` is a live local.
            let _ = unsafe { ClientToScreen(s.hwnd, &mut at) };
            (s.target.as_ref().and_then(Target::frame_waitable), at)
        };
        let made = |e: &Editor| {
            let s = e.state.borrow();
            s.target.as_ref().unwrap().ink_chunk_counts().0
        };
        let mut before = made(&e);
        assert_eq!(before, 30);
        // What was made since the last call.
        let mut more = |e: &Editor| {
            let now = made(e);
            now - std::mem::replace(&mut before, now)
        };
        let ctrl_notch = (120 << 16) | 0x8;
        for k in 0.. {
            assert!(k < 12, "no power of two passed");
            send(&e, WM_MOUSEWHEEL, ctrl_notch, Point { x: at.x, y: at.y });
            e.on_frame(mine);
            assert_eq!(more(&e), 0, "notch {k}");
            if e.state.borrow().ink_stands_in {
                break;
            }
        }
        let mut settle = |e: &Editor| {
            for k in 0.. {
                let n = more(e);
                assert!(n <= INK_ONCE_SETTLED, "settled frame {k} made {n}");
                if !e.state.borrow().ink_stands_in {
                    break;
                }
                assert!(k < 30, "never done");
                e.on_frame(mine);
            }
        };
        let due = e.state.borrow().wheel_until;
        e.state.borrow_mut().frame_clock = Some(due);
        send(&e, WM_TIMER, WHEEL_TIMER, Point { x: 0, y: 0 });
        e.state.borrow_mut().frame_clock = None;
        settle(&e);
        assert_eq!(made(&e), 60, "each stroke once for each of the two scales");
        // The slider's step: no timer follows it.
        {
            let mut s = e.state.borrow_mut();
            let c = s.canvas();
            let middle = PointF {
                x: c.width() as f32 / 2.0,
                y: c.height() as f32 / 2.0,
            };
            s.zoom_by(8, middle);
            s.parts.push(c);
            s.paint_now().unwrap();
            assert!(s.ink_stands_in);
        }
        settle(&e);
        // All of it exact: a whole frame has nothing left to make.
        let all = made(&e);
        assert!(all > 60);
        let mut s = e.state.borrow_mut();
        s.whole = true;
        s.paint_now().unwrap();
        s.show = false;
        assert_eq!(s.target.as_ref().unwrap().ink_chunk_counts().0, all);
    }

    /// A tall picture opens fitted to the width with its first frame painted before the window
    /// shows, as any picture does, not left to the messages of its showing.
    #[test]
    fn a_picture_opened_at_its_width_is_painted_before_the_window_shows() {
        let e = editor_with_text(Arc::new(Bitmap::new(Size { w: 128, h: 30_000 })));
        let s = e.state.borrow();
        assert!(!s.fitted, "opened at its width");
        assert_eq!(s.presented, None, "the whole window, not parts of it");
        assert_eq!(s.image.as_ref().unwrap().tiles_made(), 1);
    }

    /// The tile made ahead stays when the wheel stops short of it: going on makes no second
    /// one, and the frame that reaches it takes it.
    #[test]
    fn a_tile_made_ahead_waits_for_the_wheel_to_go_on() {
        let e = editor_with_text(Arc::new(Bitmap::new(Size { w: 128, h: 30_000 })));
        let mine = {
            let mut s = e.state.borrow_mut();
            s.show = true;
            // The window's lower edge two notches and a half short of the second tile's rows.
            let zoom = s.zoom;
            let y = s.canvas().bottom as f32 + 2.5 * s.px(SCROLL_DIP) as f32 - 4160.0 * zoom.factor;
            let x = s.pan.x;
            s.set_view(zoom, PointF { x, y });
            s.paint_now().unwrap();
            s.target.as_ref().and_then(Target::frame_waitable)
        };
        let look = |e: &Editor| {
            let s = e.state.borrow();
            let image = s.image.as_ref().unwrap();
            (image.row_ahead(), image.tiles_made())
        };
        let at = Point { x: 0, y: 0 };
        let down = usize::from(-120i16 as u16) << 16;
        for step in 0..2 {
            send(&e, WM_MOUSEWHEEL, down, at);
            e.on_frame(mine);
            assert_eq!(look(&e), (Some(1), 1), "step {step}, short of the tile");
            let due = e.state.borrow().wheel_until;
            e.state.borrow_mut().frame_clock = Some(due - WHEEL_SETTLE / 2);
            send(&e, WM_TIMER, WHEEL_TIMER, at);
            assert!(e.state.borrow().wheeling);
            e.state.borrow_mut().frame_clock = Some(due);
            send(&e, WM_TIMER, WHEEL_TIMER, at);
            assert!(!e.state.borrow().wheeling);
            e.state.borrow_mut().frame_clock = None;
            e.on_frame(mine);
            assert_eq!(look(&e), (Some(1), 1), "settled after step {step}");
        }
        send(&e, WM_MOUSEWHEEL, down, at);
        e.on_frame(mine);
        assert_eq!(look(&e), (None, 2), "reached");
        e.state.borrow_mut().show = false;
    }

    /// Where opening an editor's time goes, step by step, for a 4K and a 3840 x 30,000
    /// picture, the window never shown: run by hand, provisional. The first open of a
    /// process also makes the renderer.
    #[test]
    #[ignore = "measure: run by hand on the graphics card"]
    fn measure_editor_open_steps() {
        snip_win::set_dpi_awareness().unwrap();
        for (label, size) in [
            ("4k", Size { w: 3840, h: 2160 }),
            ("tall", Size { w: 3840, h: 30_000 }),
        ] {
            let picture = Arc::new(Bitmap::new(size));
            for round in 0..6 {
                let t = Instant::now();
                let e = Editor::open_with(
                    Arc::clone(&picture),
                    None,
                    EditorOptions {
                        show: false,
                        auto_copy: false,
                        ..EditorOptions::default()
                    },
                )
                .unwrap();
                let total = t.elapsed().as_secs_f64() * 1000.0;
                let [window, target, image, painted] = e.open_steps();
                eprintln!(
                    "MEASURE editor-open {label} round={round} window_ms={window:.2} \
                     target_ms={:.2} image_ms={:.2} paint_ms={:.2} open_ms={total:.2}",
                    target - window,
                    image - target,
                    painted - image,
                );
                drop(e);
            }
        }
    }

    /// How long Save holds the window's thread, waiting for the file (as before) and in the
    /// background, at 4K and 3840 x 30,000 with a drawing: run by hand, provisional.
    #[test]
    #[ignore = "measure: run by hand on the graphics card"]
    fn measure_save_on_the_window_s_thread() {
        snip_win::set_dpi_awareness().unwrap();
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("snip-core-save-measure-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (label, w, h) in [("4k", 3840, 2160), ("tall", 3840, 30_000)] {
            let e = Editor::open_with(
                pattern(w, h),
                None,
                EditorOptions {
                    show: false,
                    auto_copy: false,
                    ..EditorOptions::default()
                },
            )
            .unwrap();
            e.mark_modified_for_tests();
            for round in 0..4 {
                for (how, name) in [(Saving::Wait, "wait"), (Saving::Background, "background")] {
                    for format in [ImageFormat::Png, ImageFormat::Jpg] {
                        let file = dir.join(format!("{label}-{name}-{round}.{format:?}"));
                        let t = Instant::now();
                        assert!(e.state.borrow_mut().save_to(file.clone(), format, how));
                        let held = t.elapsed().as_secs_f64() * 1000.0;
                        let until = Instant::now() + Duration::from_secs(30);
                        while !file.exists() && Instant::now() < until {
                            std::thread::sleep(Duration::from_millis(1));
                        }
                        let total = t.elapsed().as_secs_f64() * 1000.0;
                        e.state.borrow_mut().read_answers(true);
                        eprintln!(
                            "MEASURE save {label} {name} {format:?} round={round} \
                             ui_held_ms={held:.2} file_ms={total:.1}"
                        );
                    }
                }
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_reset_keeps_glass_until_the_flyout_finishes_closing() {
        for expired in [false, true] {
            let e = animated_editor_with_text(true);
            let start = Instant::now();
            e.state.borrow_mut().frame_clock = Some(start);
            click(&e, ControlId::Pen);
            click(&e, ControlId::Pen);
            e.state.borrow_mut().paint_now().unwrap();
            let leaving = start + Duration::from_secs(1);
            e.state.borrow_mut().frame_clock = Some(leaving);
            press_key(&e, VK_ESCAPE.0);
            let mut s = e.state.borrow_mut();
            s.paint_now().unwrap();
            assert!(s.markup.flyout.is_none());
            assert!(s.flyout_motion.ghost(leaving).is_some());
            let picture = s.flyout_scene.as_ref().unwrap().target.read_back().unwrap();
            if expired {
                s.frame_clock = Some(leaving + snip_render::CLOSE);
            }
            s.renderer.simulate_device_lost();
            assert!(s.recover());
            if expired {
                assert!(s.flyout_scene.is_none());
            } else {
                let restored = s
                    .flyout_scene
                    .as_ref()
                    .expect("restore exiting flyout")
                    .target
                    .read_back()
                    .unwrap();
                assert!(restored == picture);
            }
            s.paint_now().unwrap();
        }
    }

    #[test]
    fn a_reset_keeps_the_fading_picker_on_the_new_device() {
        for expired in [false, true] {
            let e = animated_editor_with_text(true);
            let start = Instant::now();
            e.state.borrow_mut().frame_clock = Some(start);
            click(&e, ControlId::ColorPick);
            e.state.borrow_mut().paint_now().unwrap();
            let leaving = start + Duration::from_secs(1);
            e.state.borrow_mut().frame_clock = Some(leaving);
            click(&e, ControlId::Back);
            let mut s = e.state.borrow_mut();
            assert!(s.picker.is_none() && s.picker_leaving.is_some());
            let picture = s.picker_scene.as_ref().unwrap().target.read_back().unwrap();
            if expired {
                s.frame_clock = Some(leaving + snip_render::CLOSE);
            }
            s.renderer.simulate_device_lost();
            assert!(s.recover());
            if expired {
                assert!(s.picker_scene.is_none());
            } else {
                let restored = s.picker_scene.as_ref().unwrap().target.read_back().unwrap();
                assert!(restored == picture);
            }
            s.paint_now().unwrap();
        }
    }

    #[test]
    fn a_failed_target_can_recover_without_a_display_signal() {
        let e = animated_editor_with_text(true);
        let mut s = e.state.borrow_mut();
        let now = Instant::now();
        s.frame_clock = Some(now);
        // The shared renderer is back, but creating this window's target failed.
        s.renderer.simulate_device_lost();
        s.renderer.recover_if_lost().unwrap();
        let generation = s.renderer.generation();
        s.target = None;
        s.image = None;
        s.deferred = true;
        s.recovery_failed(true);
        let (after, failed) = s.recover_after.unwrap();
        assert_eq!(failed, generation);
        assert!(after > now && !s.deferred);
        drop(s);
        e.follow_device();
        let mut s = e.state.borrow_mut();
        assert!(s.target.is_none(), "Core just saw this editor's reset");
        s.schedule();
        assert!(s.target.is_none(), "no retry on every mouse move");
        s.frame_clock = Some(after);
        s.schedule();
        assert!(s.recover_after.is_none());
        assert!(s.target.is_some() && s.image.is_some());
        assert_eq!(s.built_on, generation);
        assert_eq!(s.renderer.generation(), generation);
        assert!(!s.whole, "paint the frame without a display signal");
    }

    #[test]
    fn a_device_lost_again_while_recovering_gives_the_frame_up_after_one_retry() {
        // Recovery paints once, never recursing into itself.
        snip_win::set_dpi_awareness().unwrap();
        let picture = Arc::new(Bitmap::new(Size { w: 200, h: 100 }));
        let e = Editor::open_with(
            picture,
            None,
            EditorOptions {
                show: false,
                auto_copy: false,
                ..EditorOptions::default()
            },
        )
        .unwrap();
        let mut s = e.state.borrow_mut();
        s.lose_paints = (3, 0);
        s.whole = true;
        s.paint_logged(false);
        assert_eq!(s.lose_paints, (1, 2), "(losses left, paints tried)");
    }

    /// The clipboard's answers reach the window as they do from its thread, without the
    /// clipboard: a copy by hand that worked says "Copied to clipboard" (no top toast), one
    /// that failed (on the clipboard, or before it as the picture was made) says "Couldn't
    /// copy that image." (`ErrorCopyToClipboard`), an automatic one
    /// says nothing.
    #[test]
    fn editor_copy_says_copied_or_couldn_t_and_auto_copy_says_nothing() {
        snip_win::set_dpi_awareness().unwrap();
        let picture = Arc::new(Bitmap::new(Size { w: 200, h: 100 }));
        let e = Editor::open_with(
            picture,
            None,
            EditorOptions {
                show: false,
                auto_copy: false,
                ..EditorOptions::default()
            },
        )
        .unwrap();
        let answer = |by_hand: bool, copied: CopyEnd| {
            let hwnd = {
                let mut s = e.state.borrow_mut();
                let manual = by_hand.then_some(s.auto_ticket);
                s.picture_notice = manual.map(|ticket| (ticket, "Copied to clipboard"));
                s.answers.list.lock().unwrap().push((manual, copied));
                s.hwnd
            };
            // SAFETY: our own window, on its thread.
            unsafe { SendMessageW(hwnd, WM_EDITOR_WAKE, Some(WPARAM(0)), Some(LPARAM(0))) };
        };
        answer(false, CopyEnd::Copied);
        assert_eq!(e.toast(), None, "an automatic copy says nothing");
        answer(true, CopyEnd::Newer);
        assert_eq!(e.toast(), None, "something newer was copied and stays");
        answer(true, CopyEnd::Failed);
        assert_eq!(
            e.toast().as_deref(),
            Some("Couldn\u{2019}t copy that image")
        );
        assert_eq!(toast_kind(&e), Some(ToastKind::Problem));
        answer(true, CopyEnd::Copied);
        assert_eq!(e.toast().as_deref(), Some("Copied to clipboard"));
        assert!(
            e.take_requests().is_empty(),
            "the editor's own toast, not the app's top one"
        );
        // The picture could not be made: nothing reaches the clipboard, the same message.
        e.state.borrow_mut().fail_flatten = true;
        e.state.borrow_mut().copy_by_hand(false);
        assert_eq!(
            e.toast().as_deref(),
            Some("Couldn\u{2019}t copy that image")
        );
        assert_eq!(toast_kind(&e), Some(ToastKind::Problem));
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

    /// Every editor message goes in its toast, a failed save too (no message
    /// box), in Snipping Tool's words (`ErrorSaving`).
    #[test]
    fn a_failed_save_says_so_in_the_toast() {
        let file = PathBuf::from("never-written.png");
        let e = plain_editor(Some(file.clone()), false);
        e.state.borrow_mut().fail_flatten = true;
        assert!(!e.state.borrow_mut().save_over_file(Saving::Wait));
        assert_eq!(
            e.toast().as_deref(),
            Some("Couldn\u{2019}t save that image")
        );
        assert_eq!(toast_kind(&e), Some(ToastKind::Problem));
        assert!(!file.exists());
    }

    /// Save from the command row or the keys encodes and writes on a thread of its own:
    /// the window goes on meanwhile, and the answer brings "File saved", the file, the
    /// title and the drawing marked saved; one changed meanwhile stays unsaved. A save the
    /// close waits on is written at once, the same bytes.
    #[test]
    fn a_save_is_written_off_the_window_s_thread_and_its_answer_marks_it_saved() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("snip-core-bg-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("picture.png");
        let e = plain_editor(Some(file.clone()), false);
        e.mark_modified_for_tests();
        // Held before it encodes: the call has returned with nothing written yet.
        let (release, gate) = std::sync::mpsc::channel();
        e.state.borrow_mut().save_gate = Some(gate);
        assert!(e.state.borrow_mut().save_over_file(Saving::Background));
        assert!(!file.exists() && e.toast().is_none() && e.is_modified());
        let session_may_end = crate::app::finish_saves_for_session_end;
        assert!(!session_may_end(Duration::ZERO), "a sign-out waits for it");
        release.send(()).unwrap();
        assert!(session_may_end(Duration::from_secs(10)) && file.exists());
        e.state.borrow_mut().read_answers(true);
        assert_eq!(e.toast().as_deref(), Some("File saved"));
        assert!(!e.is_modified(), "marked saved");
        let background = std::fs::read(&file).unwrap();
        // The same bytes as a save that waits.
        let waited = dir.join("waited.png");
        {
            let mut s = e.state.borrow_mut();
            assert!(s.save_to(waited.clone(), ImageFormat::Png, Saving::Wait));
        }
        assert_eq!(std::fs::read(&waited).unwrap(), background);
        assert_eq!(e.title(), window_title(Some(&waited)));
        // Changed before the answer is read: the file has the older drawing, so it stays
        // unsaved.
        e.state.borrow_mut().toast = None;
        let (release, gate) = std::sync::mpsc::channel();
        e.state.borrow_mut().save_gate = Some(gate);
        assert!(e.state.borrow_mut().save_over_file(Saving::Background));
        e.mark_modified_for_tests();
        release.send(()).unwrap();
        e.state.borrow_mut().join_save();
        assert!(session_may_end(Duration::ZERO));
        e.state.borrow_mut().read_answers(true);
        assert_eq!(e.toast().as_deref(), Some("File saved"));
        assert!(e.is_modified(), "changed after the save took it");
        drop(e);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn undo_during_save_moves_the_clean_point_to_the_drawing_written() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("snip-core-save-undo-{}", std::process::id()));
        for save_as in [false, true] {
            let e = plain_editor(Some(dir.join("first.png")), false);
            e.mark_modified_for_tests();
            let (release, gate) = std::sync::mpsc::channel();
            {
                let mut s = e.state.borrow_mut();
                assert!(s.save_over_file(Saving::Wait));
                assert!(s.markup.doc.clear());
                s.save_gate = Some(gate);
                let to = dir.join(if save_as { "second.png" } else { "first.png" });
                assert!(s.save_to(to, ImageFormat::Png, Saving::Background));
                assert!(s.markup.doc.undo());
            }
            let pending = e.is_modified();
            release.send(()).unwrap();
            assert!(e.state.borrow_mut().finish_saves());
            assert!(e.is_modified(), "the file no longer contains the redaction");
            assert!(
                pending,
                "Quit must consult the editor before the answer too"
            );
            assert!(e.state.borrow_mut().markup.doc.redo());
            assert!(!e.is_modified(), "the removal is what was written");
            assert!(e.state.borrow_mut().markup.doc.undo());
            e.state.borrow_mut().close_asked(false);
            assert!(e.is_open() && e.asking());
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_save_answer_cannot_mark_a_new_branch_at_the_same_depth_clean() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("snip-core-save-branch-{}", std::process::id()));
        let e = plain_editor(Some(dir.join("picture.png")), false);
        e.mark_modified_for_tests();
        let mut s = e.state.borrow_mut();
        assert!(s.save_over_file(Saving::Wait));
        let (release, gate) = std::sync::mpsc::channel();
        assert!(s.markup.doc.clear());
        s.save_gate = Some(gate);
        assert!(s.save_over_file(Saving::Background));
        assert!(s.markup.doc.undo());
        assert!(s.markup.doc.set_crop(Some(rect(5, 5, 80, 80))));
        release.send(()).unwrap();
        assert!(s.finish_saves());
        assert!(s.markup.doc.is_modified());
        assert!(s.markup.doc.undo());
        assert!(s.markup.doc.is_modified(), "the old clean point is gone");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn two_editors_keep_the_newer_save_even_with_different_path_case() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("snip-core-save-two-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Picture.png");
        for how in [Saving::Wait, Saving::Background] {
            std::fs::write(&path, b"before").unwrap();
            let a = plain_editor(None, false);
            let b = plain_editor(Some(dir.join("PICTURE.PNG")), false);
            b.mark_modified_for_tests();
            let (release, gate) = std::sync::mpsc::channel();
            a.state.borrow_mut().save_gate = Some(gate);
            assert!(a.state.borrow_mut().save_to(
                path.clone(),
                ImageFormat::Png,
                Saving::Background
            ));
            assert!(b.state.borrow_mut().save_over_file(how));
            assert!(b.state.borrow_mut().finish_saves());
            let masked = std::fs::read(&path).unwrap();
            release.send(()).unwrap();
            let first = a.state.borrow_mut().finish_saves();
            assert!(
                std::fs::read(&path).unwrap() == masked,
                "an older save landed last"
            );
            assert!(!first && toast_kind(&a) == Some(ToastKind::Problem));
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Saves of one window are written in the order they were asked for: an earlier, slower
    /// one never lands on top of a later one's file.
    #[test]
    fn a_later_save_is_never_overwritten_by_an_earlier_one_still_running() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("snip-core-save-order-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("picture.png");
        let e = plain_editor(Some(file.clone()), false);
        e.mark_modified_for_tests();
        let (release, gate) = std::sync::mpsc::channel();
        e.state.borrow_mut().save_gate = Some(gate);
        assert!(e.state.borrow_mut().save_over_file(Saving::Background));
        e.state
            .borrow_mut()
            .markup
            .doc
            .add(snip_draw::Object::Redaction(snip_draw::Redaction {
                rect: RectF {
                    left: 100.0,
                    top: 50.0,
                    right: 150.0,
                    bottom: 90.0,
                },
            }));
        // A blocking save has to wait for the earlier worker. Release
        // it at that join and require the answer before the call returns.
        e.state.borrow_mut().release_at_join = Some(release);
        assert!(e.state.borrow_mut().save_over_file(Saving::Wait));
        assert!(e.state.borrow().release_at_join.is_none());
        assert!(crate::app::finish_saves_for_session_end(Duration::ZERO));
        e.state.borrow_mut().read_answers(true);
        assert!(!e.is_modified());
        let expected = dir.join("expected.png");
        assert!(
            e.state
                .borrow_mut()
                .save_to(expected.clone(), ImageFormat::Png, Saving::Wait)
        );
        assert!(
            std::fs::read(&file).unwrap() == std::fs::read(&expected).unwrap(),
            "the file has the older drawing"
        );
        drop(e);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Save pressed while a Save as is still being written goes to the file chosen there,
    /// without waiting, and never to the one open before, also when the new one cannot be
    /// written.
    #[test]
    fn save_during_a_save_as_goes_to_the_new_file() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("snip-core-save-as-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let original = dir.join("original.png");
        // A file where the second case's folder would be: nothing can be written there.
        std::fs::write(dir.join("blocked"), b"in the way").unwrap();
        for (to, works) in [("copy.png", true), ("blocked/copy.png", false)] {
            std::fs::write(&original, b"the original").unwrap();
            let to = dir.join(to);
            let e = plain_editor(Some(original.clone()), false);
            e.mark_modified_for_tests();
            let (release, gate) = std::sync::mpsc::channel();
            e.state.borrow_mut().save_gate = Some(gate);
            {
                let mut s = e.state.borrow_mut();
                assert!(s.save_to(to.clone(), ImageFormat::Png, Saving::Background));
                // Returns with the first save still held: nothing waits for it.
                assert!(s.save_over_file(Saving::Background));
            }
            release.send(()).unwrap();
            assert_eq!(e.state.borrow_mut().finish_saves(), works);
            assert_eq!(to.exists(), works);
            assert_eq!(std::fs::read(&original).unwrap(), b"the original");
            let open = if works { &to } else { &original };
            assert_eq!(e.title(), window_title(Some(open)));
            assert_eq!(e.is_modified(), !works);
            // With every answer read, Save is over the open file again.
            assert!(e.state.borrow().saving_to.is_none());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn editor_save_as_free_name_never_replaces_a_late_arrival() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("snip-core-save-new-name-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let chosen = dir.join("chosen.png");
        let e = plain_editor(None, false);
        e.mark_modified_for_tests();
        let (release, gate) = std::sync::mpsc::channel();
        {
            let mut s = e.state.borrow_mut();
            s.save_gate = Some(gate);
            s.test_save_path = Some(chosen.clone());
            assert!(s.save_as(Saving::Background));
            // Another program puts a file at the chosen free name before writing finishes.
            std::fs::write(&chosen, b"other program").unwrap();
            // A follow-up Save while the first is still running must not replace it either.
            assert!(s.save_over_file(Saving::Background));
        }
        release.send(()).unwrap();
        assert!(!e.state.borrow_mut().finish_saves());
        assert_eq!(std::fs::read(&chosen).unwrap(), b"other program");
        assert!(e.is_modified());
        assert!(e.state.borrow().file.is_none());
        assert!(e.state.borrow().failed_save);
        assert_eq!(toast_kind(&e), Some(ToastKind::Problem));
        assert_eq!(e.toast().as_deref(), Some(SAVE_EXISTS));

        // Choosing another free name succeeds and leaves the other program's file alone.
        let other = dir.join("other.png");
        e.state.borrow_mut().test_save_path = Some(other.clone());
        assert!(e.state.borrow_mut().save_as(Saving::Wait));
        assert!(!e.is_modified());
        assert_eq!(e.state.borrow().file.as_deref(), Some(other.as_path()));
        assert_eq!(std::fs::read(&chosen).unwrap(), b"other program");

        // Choosing an existing file in Save as (confirmed overwrite) still replaces it.
        e.mark_modified_for_tests();
        e.state.borrow_mut().test_save_path = Some(chosen.clone());
        assert!(e.state.borrow_mut().save_as(Saving::Wait));
        assert!(!e.is_modified());
        assert_ne!(std::fs::read(&chosen).unwrap(), b"other program");

        // A follow-up Save while a new-name Save as is still running succeeds when free.
        let fresh = dir.join("fresh.png");
        let (release, gate) = std::sync::mpsc::channel();
        {
            let mut s = e.state.borrow_mut();
            s.save_gate = Some(gate);
            s.test_save_path = Some(fresh.clone());
            assert!(s.save_as(Saving::Background));
            assert!(s.save_over_file(Saving::Background));
        }
        release.send(()).unwrap();
        assert!(e.state.borrow_mut().finish_saves());
        assert!(fresh.is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Save puts the drawing in the open file itself, waiting or in the background: what was
    /// hidden is in no file left beside it.
    #[test]
    fn saving_writes_over_the_open_file_and_leaves_no_other() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("snip-core-save-over-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("picture.png");
        for how in [Saving::Wait, Saving::Background] {
            std::fs::write(&file, b"as taken").unwrap();
            let e = plain_editor(Some(file.clone()), false);
            e.mark_modified_for_tests();
            assert!(e.state.borrow_mut().save_over_file(how));
            assert!(e.state.borrow_mut().finish_saves());
            assert!(!e.is_modified());
            assert_ne!(std::fs::read(&file).unwrap(), b"as taken");
            let files = std::fs::read_dir(&dir).unwrap().count();
            assert_eq!(files, 1, "only the open file");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Closing right after Save hides the window at once, with no question about edits
    /// already on their way to the file, and closes it once the file is written. A save that
    /// fails, or ends without an answer, brings it back. Quitting waits for the file, and so
    /// does an editor dropped as Core ends.
    #[test]
    fn closing_right_after_a_save_hides_the_window_until_the_file_is_written() {
        thread_local! {
            static SHOWN: std::cell::RefCell<Vec<SHOW_WINDOW_CMD>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("snip-core-save-close-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // A nonblocking close must leave the save held. A blocking
        // close and Drop have to join it, which releases the worker.
        let saving = |file: &Path| {
            let e = plain_editor(Some(file.to_path_buf()), false);
            e.mark_modified_for_tests();
            // Only a deadlock guard. No test depends on when it fires.
            let (release, held) = std::sync::mpsc::channel();
            let (open, gate) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = held.recv_timeout(Duration::from_secs(5));
                let _ = open.send(());
            });
            let mut s = e.state.borrow_mut();
            s.save_gate = Some(gate);
            s.release_at_join = Some(release);
            assert!(s.save_over_file(Saving::Background));
            s.fg_hooks.show_window = |_, how| SHOWN.with_borrow_mut(|l| l.push(how));
            s.fg_hooks.full_screen_app = || None;
            drop(s);
            e
        };
        let release = |e: &Editor| {
            let held = e.state.borrow_mut().release_at_join.take().unwrap();
            held.send(()).unwrap();
        };
        let close = |e: &Editor| {
            // As a shown window for the calls that hide it; the window itself stays hidden.
            e.state.borrow_mut().show = true;
            e.state.borrow_mut().close_asked(false);
            e.state.borrow_mut().show = false;
        };
        let answered = |e: &Editor| {
            let running = e.state.borrow_mut().save_running.take();
            running.unwrap().join().unwrap();
            e.state.borrow_mut().show = true;
            e.state.borrow_mut().read_answers(true);
            if e.is_open() {
                e.state.borrow_mut().show = false;
            }
        };
        let shown = || SHOWN.with_borrow_mut(std::mem::take);

        let closed = dir.join("closed.png");
        let e = saving(&closed);
        close(&e);
        assert!(!closed.exists(), "nothing waited for the file");
        assert_eq!(shown(), [SW_HIDE]);
        assert!(
            e.is_open() && !e.asking() && e.is_modified(),
            "not let go yet"
        );
        send(&e, WM_CLOSE, 0, Point { x: 0, y: 0 });
        send(&e, WM_TIMER, CLOSING_TIMER, Point { x: 0, y: 0 });
        assert!(e.is_open(), "still being written");
        assert!(e.state.borrow().release_at_join.is_some());
        release(&e);
        answered(&e);
        assert!(!e.is_open() && closed.exists());
        assert_eq!(shown(), []);

        // A file where the folder should be: the save fails.
        let e = saving(&closed.join("never.png"));
        close(&e);
        release(&e);
        answered(&e);
        assert_eq!(shown(), [SW_HIDE, SW_SHOW], "back");
        assert!(e.is_open() && !e.asking() && e.is_modified());
        assert_eq!(
            e.toast().as_deref(),
            Some("Couldn\u{2019}t save that image")
        );
        drop(e);

        // The save's thread is gone and never answered: the window asks again.
        let e = saving(&dir.join("unanswered.png"));
        close(&e);
        release(&e);
        let running = e.state.borrow_mut().save_running.take();
        running.unwrap().join().unwrap();
        e.state.borrow().answers.saves.lock().unwrap().clear();
        e.state
            .borrow()
            .answers
            .pending
            .store(false, Ordering::Release);
        send(&e, WM_TIMER, CLOSING_TIMER, Point { x: 0, y: 0 });
        assert!(e.is_open() && e.asking() && e.is_modified());
        drop(e);

        // Quitting asks each editor to close: this one waits for its file.
        let quit = dir.join("quit.png");
        let e = saving(&quit);
        close(&e);
        assert!(e.ask_close() && quit.exists());
        assert!(e.state.borrow().release_at_join.is_none());
        // Changed after the save took it: asked about once the file is written.
        let e = saving(&quit);
        e.mark_modified_for_tests();
        close(&e);
        assert!(e.is_open() && e.asking());
        assert!(e.state.borrow().release_at_join.is_none());
        drop(e);
        for hidden in [false, true] {
            let dropped = dir.join(format!("dropped-{hidden}.png"));
            let e = saving(&dropped);
            if hidden {
                close(&e);
            }
            drop(e);
            assert!(dropped.exists(), "written before Core ends");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A hidden editor with an unsaved redaction, its unsaved question asked (WM_CLOSE).
    fn asking_editor(file: Option<PathBuf>) -> Editor {
        let e = plain_editor(file, false);
        e.mark_modified_for_tests();
        send(&e, WM_CLOSE, 0, Point { x: 0, y: 0 });
        assert!(e.is_open() && e.asking(), "the question asks in the window");
        e
    }

    fn failed_write_at_close(e: &Editor) {
        {
            let mut s = e.state.borrow_mut();
            s.saves_out = 1;
            s.answers.saves.lock().unwrap().push((
                SaveRevision {
                    drawing: s.markup.doc.revision(),
                    original: false,
                    framed: false,
                },
                SaveOutcome::NeedsOtherFolder {
                    stage: snip_output::SaveStage::Write,
                    kind: snip_win::SaveFailure::DiskFull,
                    reason: "disk full".into(),
                    code: None,
                },
                Instant::now(),
            ));
            s.answers.pending.store(true, Ordering::Release);
        }
        send(e, WM_CLOSE, 0, Point { x: 0, y: 0 });
    }

    #[test]
    fn older_export_success_cannot_redirect_a_newer_failed_export() {
        for older_first in [false, true] {
            let e = plain_editor(Some("original.jpg".into()), false);
            e.mark_modified_for_tests();
            let first = e.state.borrow().markup.doc.revision();
            e.mark_modified_for_tests();
            {
                let mut s = e.state.borrow_mut();
                let revision = SaveRevision {
                    drawing: first,
                    original: false,
                    framed: false,
                };
                s.saving_to = Some((Replacement::new("first-export.png".into()), revision));
                s.saves_out = 1;
                s.answers.saves.lock().unwrap().push((
                    revision,
                    SaveOutcome::Saved("first-export.png".into()),
                    Instant::now(),
                ));
                if older_first {
                    s.read_answers(true);
                }
                s.fail_flatten = true; // No disk write, even on a wrong destination.
                s.test_picker_cancelled = Some(false);
                assert!(!s.save_to(
                    "revision-two.png".into(),
                    ImageFormat::Png,
                    Saving::Background
                ));
                s.read_answers(true);
                assert_eq!(s.file.as_deref(), Some(Path::new("first-export.png")));
                assert!(s.markup.doc.is_modified());
                assert!(s.markup.doc.undo() && !s.markup.doc.is_modified());
                assert!(s.markup.doc.redo());
            }
            assert_eq!(
                e.toast().as_deref(),
                Some(SAVE_FAILED.trim_end_matches('.'))
            );
            send(&e, WM_CLOSE, 0, Point { x: 0, y: 0 });
            assert!(e.asking());
            e.answer_question_for_tests(CloseChoice::Save);
            assert_eq!(e.state.borrow().test_picker_cancelled, Some(true));
            assert!(e.is_open() && e.needs_save_on_exit());
        }
    }

    #[test]
    fn failed_save_as_on_a_clean_file_reports_once_and_does_not_need_a_decision() {
        let e = plain_editor(Some("original.jpg".into()), false);
        failed_write_at_close(&e);
        assert!(e.is_open() && !e.asking());
        assert_eq!(
            e.toast().as_deref(),
            Some(SAVE_FAILED.trim_end_matches('.'))
        );
        assert!(!e.needs_save_on_exit() && !e.blocks_update());
        send(&e, WM_CLOSE, 0, Point { x: 0, y: 0 });
        assert!(!e.is_open());
    }

    #[test]
    fn failed_save_as_then_save_at_close_asks_for_a_target_again() {
        let e = plain_editor(Some("original.jpg".into()), false);
        e.mark_modified_for_tests();
        failed_write_at_close(&e);
        assert!(e.asking());
        {
            let mut s = e.state.borrow_mut();
            s.fail_flatten = true; // No disk write even on the wrong branch.
            s.test_picker_cancelled = Some(false);
        }
        e.answer_question_for_tests(CloseChoice::Save);
        assert_eq!(e.state.borrow().test_picker_cancelled, Some(true));
        assert!(e.is_open() && e.needs_save_on_exit());
    }

    #[test]
    fn closing_an_unchanged_editor_as_the_save_fails_keeps_the_picture() {
        let e = plain_editor(None, false);
        assert!(!e.is_modified());
        failed_write_at_close(&e);
        assert!(e.is_open() && e.asking() && e.needs_save_on_exit());
        e.answer_question_for_tests(CloseChoice::Cancel);
        assert!(e.is_open());
    }

    /// Quit asks without a message to the window, so nothing else would paint the question
    /// while the window is in front already.
    #[test]
    fn the_question_quit_asks_is_painted_at_once() {
        let e = plain_editor(None, false);
        e.mark_modified_for_tests();
        send(&e, WM_MOUSEMOVE, 0, Point { x: 5, y: 5 });
        assert!(!e.state.borrow().whole, "nothing left to paint");
        assert!(!e.ask_close() && e.asking());
        let s = e.state.borrow();
        assert!(!s.whole || s.deferred, "painted, or its next frame comes");
    }

    /// The unsaved question is a state of the window, not a modal call: it takes the keys
    /// and the mouse while it asks (a click on the picture or another close does nothing),
    /// Esc is Cancel, and Don't save closes without saving.
    #[test]
    fn the_unsaved_question_asks_in_the_window_esc_cancels_and_don_t_save_closes() {
        let e = asking_editor(None);
        click_at(&e, Point { x: 5, y: 5 });
        send(&e, WM_CLOSE, 0, Point { x: 0, y: 0 });
        assert!(e.is_open() && e.asking());
        press_key(&e, VK_ESCAPE.0);
        assert!(e.is_open() && !e.asking() && e.is_modified());
        send(&e, WM_CLOSE, 0, Point { x: 0, y: 0 });
        let discard = e.state.borrow().question.as_ref().unwrap().bar.controls[1].rect;
        click_at(&e, centre(discard));
        assert!(!e.is_open(), "closed without saving");
    }

    /// Enter is Save: with a file, the picture is saved over it and the window closes.
    #[test]
    fn enter_in_the_unsaved_question_saves_and_closes() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("snip-core-unsaved-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("edited.png");
        let e = asking_editor(Some(file.clone()));
        press_key(&e, VK_RETURN.0);
        assert!(!e.is_open());
        assert!(file.exists(), "saved over its file");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `ErrorSomethingWentWrong`: the automatic copy of an edit whose picture
    /// cannot be made says "Something went wrong." in the toast, not only in the log.
    #[test]
    fn an_automatic_copy_without_its_picture_says_something_went_wrong() {
        let e = plain_editor(None, true);
        e.state.borrow_mut().fail_flatten = true;
        e.state.borrow_mut().start_auto_copy();
        assert_eq!(e.toast().as_deref(), Some("Something went wrong"));
        assert_eq!(toast_kind(&e), Some(ToastKind::Problem));
    }

    /// `ColorPicker/Error/PickingFailed`: the picker cannot read the painted
    /// picture: it says "Unable to select a colour at this time", once while the drawing
    /// stays the same, not at every move.
    #[test]
    fn the_picker_says_when_it_cannot_read_the_picture() {
        let e = picker_editor(false, PickerCopyFormat::Last);
        let _ = e.state.borrow_mut().markup.choose_tool(Tool::Pen);
        stroke(&e, over(&e, 20.0, 20.0), over(&e, 120.0, 80.0));
        assert!(e.state.borrow().markup.has_drawing());
        e.state.borrow_mut().fail_flatten = true;
        click(&e, ControlId::ColorPick);
        send(&e, WM_MOUSEMOVE, 0, over(&e, 30.5, 250.5));
        assert_eq!(
            e.toast().as_deref(),
            Some("Unable to select a colour at this time")
        );
        assert_eq!(toast_kind(&e), Some(ToastKind::Problem));
        let since = e.state.borrow().toast.as_ref().unwrap().since;
        send(&e, WM_MOUSEMOVE, 0, over(&e, 31.5, 250.5));
        click_at(&e, over(&e, 31.5, 250.5));
        assert_eq!(e.state.borrow().toast.as_ref().unwrap().since, since);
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

    fn keep_job(job: snip_ocr::Job, done: Reply) -> bool {
        JOBS.with(|j| j.borrow_mut().push((job, done)));
        true
    }

    fn record_text(text: &str, answer: crate::win_input::TextAnswer) {
        COPIED.with(|c| c.borrow_mut().push(text.to_owned()));
        answer(true);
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

    fn images() -> usize {
        IMAGES.with(std::cell::Cell::take)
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

    #[test]
    fn picture_copy_uses_shift_on_release() {
        for (down, up, scanning) in [
            (false, true, false),
            (true, true, false),
            (true, false, false),
            (false, false, false),
            (true, true, true),
        ] {
            let e = editor_with_text(pattern(424, 274));
            pictures();
            {
                let mut s = e.state.borrow_mut();
                s.copy_image = keep_image;
                s.markup.set_scan_text(scanning);
                // No file worker here. A PNG request must report the missing
                // worker, never silently put ordinary pixels on the clipboard.
                assert!(s.png_copies.is_none());
            }
            let p = centre(e.control_rect(ControlId::Copy).unwrap());
            let button = || {
                let s = e.state.borrow();
                state_of(s.markup.shown_toolbar().unwrap(), ControlId::Copy)
            };
            let shift = |held: bool| usize::from(held) << 2;
            send(&e, WM_LBUTTONDOWN, MK_LBUTTON | shift(down), p);
            assert_eq!(button(), Some(ControlState::Pressed));
            send(&e, WM_LBUTTONUP, shift(up), p);
            assert_eq!(button(), Some(ControlState::Hovered));
            let sent = pictures();
            if up && !scanning {
                assert!(sent.is_empty());
                assert_eq!(e.toast(), Some(as_toast(COPY_FAILED)));
            } else {
                assert_eq!(sent.len(), 1);
                assert!(e.toast().is_none());
            }
        }
    }

    #[test]
    fn steps_in_a_row_copy_once_when_the_hold_ends_with_the_newest_picture() {
        let e = held_auto_copying();
        let mut s = e.state.borrow_mut();
        let start = Instant::now();
        s.frame_clock = Some(start);
        redact_step(&mut s, redaction(20.0));
        s.frame_clock = Some(start + AUTO_COPY_HOLD / 2);
        redact_step(&mut s, redaction(120.0));
        assert!(
            s.copy_due && s.copy_back.is_none(),
            "held, nothing flattened yet"
        );
        // A message queued for the first step cannot end the second step's hold.
        s.frame_clock = Some(start + AUTO_COPY_HOLD);
        drop(s);
        let tick = || send(&e, WM_TIMER, AUTO_COPY_TIMER, Point { x: 0, y: 0 });
        tick();
        let mut s = e.state.borrow_mut();
        assert!(s.copy_due && s.copy_back.is_none() && pictures().is_empty());
        s.frame_clock = Some(start + AUTO_COPY_HOLD + AUTO_COPY_HOLD / 2);
        drop(s);
        tick();
        let mut s = e.state.borrow_mut();
        assert!(!s.copy_due);
        poll_until_sent(&mut s);
        let sent = pictures();
        assert_eq!(sent.len(), 1, "one copy for both steps");
        assert_eq!(*sent[0], *s.flattened().unwrap());
        assert_eq!(
            sent[0].pixel(130, 40),
            Some([0, 0, 0, 0xff]),
            "the newest step"
        );
        for _ in 0..3 {
            s.poll_copy();
        }
        assert!(pictures().is_empty(), "nothing more follows");
    }

    #[test]
    fn a_held_copy_goes_at_once_on_deactivation_and_on_close() {
        let e = held_auto_copying();
        redact_step(&mut e.state.borrow_mut(), redaction(20.0));
        send(&e, WM_ACTIVATE, WA_INACTIVE as usize, Point { x: 0, y: 0 });
        {
            let mut s = e.state.borrow_mut();
            assert!(
                !s.copy_due && s.copy_back.is_some(),
                "started on deactivation"
            );
            poll_until_sent(&mut s);
        }
        assert_eq!(pictures().len(), 1);
        // Closed while a step's copy is held: it reaches the clipboard anyway.
        let e = held_auto_copying();
        {
            let mut s = e.state.borrow_mut();
            redact_step(&mut s, redaction(120.0));
            assert!(s.copy_due);
            s.markup.doc.mark_saved();
            s.close_asked(false);
        }
        assert!(!e.is_open());
        let sent = pictures();
        assert_eq!(sent.len(), 1, "the held copy went as the window closed");
        assert_eq!(sent[0].pixel(130, 40), Some([0, 0, 0, 0xff]));
    }

    #[test]
    fn closing_during_save_sends_the_held_mask_once_with_its_original_ticket() {
        thread_local! {
            static TICKETS: RefCell<Vec<ClipTicket>> = const { RefCell::new(Vec::new()) };
        }
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("snip-core-save-held-{}", std::process::id()));
        let e = held_auto_copying();
        let mut s = e.state.borrow_mut();
        s.copy_image = |b, ticket, done| {
            TICKETS.with_borrow_mut(|tickets| tickets.push(ticket));
            keep_image(b, ticket, done);
        };
        redact_step(&mut s, redaction(120.0));
        let ticket = s.auto_ticket;
        let (release, gate) = std::sync::mpsc::channel();
        s.save_gate = Some(gate);
        s.hold_read_back = true;
        assert!(s.save_to(
            dir.join("picture.png"),
            ImageFormat::Png,
            Saving::Background
        ));
        s.close_asked(false);
        assert!(s.closing);
        release.send(()).unwrap();
        s.save_running.take().unwrap().join().unwrap();
        s.read_answers(true);
        assert!(s.closed);
        let sent = pictures();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].pixel(130, 40), Some([0, 0, 0, 0xff]));
        assert_eq!(TICKETS.with_borrow_mut(std::mem::take), [ticket]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn save_pixels_survive_device_loss_but_give_way_to_newer_copy_requests() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("snip-core-save-copy-{}", std::process::id()));
        for cancel in [false, true] {
            let e = held_auto_copying();
            let mut s = e.state.borrow_mut();
            // The clipboard has not answered the prior edit. The latest one
            // must still go on close unless the user chose another copy.
            redact_step(&mut s, redaction(20.0));
            s.fire_held_copy(true);
            poll_until_sent(&mut s);
            assert_eq!(pictures().len(), 1);
            redact_step(&mut s, redaction(120.0));
            assert!(s.auto.wanted());
            assert!(s.save_to(dir.join("picture.png"), ImageFormat::Png, Saving::Wait));
            if cancel {
                s.copy_text = |_, answer| answer(true);
                s.copy_words("newer");
            }
            s.renderer.simulate_device_lost();
            assert!(s.recover());
            s.fail_flatten = true;
            s.close_asked(false);
            let sent = pictures();
            assert_eq!(sent.len(), usize::from(!cancel));
            if !cancel {
                assert_eq!(sent[0].pixel(130, 40), Some([0, 0, 0, 0xff]));
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A finished step: a redaction over `rect`, then the end of its message.
    fn redact_step(s: &mut State, rect: RectF) {
        s.markup
            .doc
            .add(snip_draw::Object::Redaction(snip_draw::Redaction { rect }));
        s.auto.note(Effect::Changed);
        s.after_message();
    }

    /// Polls the automatic copy as the window's messages do, until it has gone.
    fn poll_until_sent(s: &mut State) {
        let end = Instant::now() + Duration::from_secs(5);
        while s.copy_back.is_some() && Instant::now() < end {
            s.poll_copy();
            std::thread::yield_now();
        }
        assert!(s.copy_back.is_none(), "the picture came back");
    }

    #[test]
    fn an_automatic_black_box_can_go_straight_to_the_clipboard_owner() {
        static SENT: Mutex<Option<(SaveInput, ClipTicket)>> = Mutex::new(None);
        let e = editor_with_text(pattern(800, 600));
        let mut s = e.state.borrow_mut();
        s.copy_image = |b, ticket, done| {
            assert!(SENT.lock().unwrap().replace((b, ticket)).is_none());
            done(Ok(()));
        };
        s.auto_copy = true;
        s.copy_hold = AUTO_COPY_HOLD;
        redact_step(&mut s, redaction(20.0));
        let expected = s.flattened().unwrap();
        let before = s.renderer.copies().1;
        let ticket = s.auto_ticket;
        s.fire_held_copy(true);
        poll_until_sent(&mut s);
        s.row_copies.finish();
        let (input, delivered) = SENT.lock().unwrap().take().unwrap();
        assert_eq!(delivered, ticket);
        assert_eq!(copy_pixels(input), expected);
        assert!(s.read_answers(true));
        assert_eq!(s.auto, AutoCopy::default());
        assert_eq!(s.renderer.copies().1, before);
    }

    #[test]
    fn saving_on_close_writes_the_edited_rows_without_reading_the_image_again() {
        let dir = crate::fixtures::test_dir("close-rows");
        let path = dir.join("held.png");
        std::fs::write(&path, b"old file").unwrap();
        let e = editor_with_text(pattern(800, 600));
        let (expected, before) = {
            let mut s = e.state.borrow_mut();
            s.auto_copy = false;
            s.file = Some(path.clone());
            s.test_picker_cancelled = Some(false);
            redact_step(&mut s, redaction(20.0));
            let expected = s.flattened().unwrap();
            s.ask_unsaved();
            (expected, s.renderer.copies().1)
        };
        e.answer_question_for_tests(CloseChoice::Save);
        let bytes = std::fs::read(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        let _ = std::fs::remove_dir(dir);
        let s = e.state.borrow();
        assert!(s.closed && !s.failed_save);
        assert_eq!(s.test_picker_cancelled, Some(false));
        assert_eq!(snip_output::encode::decode_png(&bytes).unwrap(), *expected);
        assert_eq!(s.renderer.copies().1, before);
    }

    #[test]
    fn a_large_automatic_crop_is_assembled_off_the_window_thread() {
        static SENT: Mutex<Option<(SaveInput, ClipTicket, std::thread::ThreadId)>> =
            Mutex::new(None);
        for (w, h) in [(800, 600), (1600, 1200)] {
            let e = editor_with_text(pattern(w, h));
            let mut s = e.state.borrow_mut();
            s.copy_image = |b, ticket, done| {
                let previous =
                    SENT.lock()
                        .unwrap()
                        .replace((b, ticket, std::thread::current().id()));
                assert!(previous.is_none());
                done(Ok(()));
            };
            s.auto_copy = true;
            s.copy_hold = AUTO_COPY_HOLD;
            assert!(s.markup.doc.set_crop(Some(rect(11, 13, 781, 582))));
            s.auto.note(Effect::Changed);
            s.after_message();
            let ticket = s.auto_ticket;
            assert!(s.copy_due);
            s.fire_held_copy(true);
            s.row_copies.finish();
            let (actual, issued, worker) = SENT.lock().unwrap().take().unwrap();
            assert_eq!(ticket, issued);
            if w == 800 {
                assert!(matches!(actual, SaveInput::Rows(_)));
            } else {
                assert!(matches!(actual, SaveInput::Ready(_)));
                assert_ne!(worker, std::thread::current().id());
            }
            assert_eq!(copy_pixels(actual), s.flattened().unwrap());
            assert!(s.read_answers(true));
            assert_eq!(s.auto, AutoCopy::default());
        }
    }

    #[test]
    fn a_background_save_keeps_its_rows_through_the_automatic_hold() {
        static SENT: Mutex<Option<(SaveInput, ClipTicket)>> = Mutex::new(None);
        let dir = crate::fixtures::test_dir("held-rows");
        let path = dir.join("held.png");
        let e = editor_with_text(pattern(800, 600));
        let mut s = e.state.borrow_mut();
        s.copy_image = |b, ticket, done| {
            assert!(SENT.lock().unwrap().replace((b, ticket)).is_none());
            done(Ok(()));
        };
        s.auto_copy = true;
        s.copy_hold = AUTO_COPY_HOLD;
        assert!(s.markup.doc.set_crop(Some(rect(11, 13, 781, 582))));
        redact_step(&mut s, redaction(20.0));
        let ticket = s.auto_ticket;
        assert!(s.copy_due);
        let expected = s.flattened().unwrap();
        assert!(s.save_to(path.clone(), ImageFormat::Png, Saving::Background));
        assert!(s.finish_saves());
        let bytes = std::fs::read(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        let _ = std::fs::remove_dir(dir);
        assert_eq!(snip_output::encode::decode_png(&bytes).unwrap(), *expected);
        assert!(SENT.lock().unwrap().is_none());
        assert!(matches!(
            s.shared_output.for_save(s.markup.doc.revision()),
            Some(SaveInput::Rows(_))
        ));
        // The saved snapshot is enough even if the device has gone.
        s.image = None;
        s.fire_held_copy(true);
        s.row_copies.finish();
        let (input, issued) = SENT.lock().unwrap().take().unwrap();
        assert_eq!(issued, ticket);
        assert!(matches!(input, SaveInput::Rows(_)));
        assert_eq!(copy_pixels(input), expected);
        assert!(s.read_answers(true));
        assert_eq!(s.auto, AutoCopy::default());
    }

    #[test]
    fn large_manual_copies_share_the_clicked_crop_without_assembling_it_here() {
        for (w, h, marked) in [
            (800, 600, false),
            (800, 600, true),
            (1600, 1200, false),
            (1600, 1200, true),
        ] {
            let e = editor_with_text(pattern(w, h));
            let mut s = e.state.borrow_mut();
            assert!(s.markup.doc.set_crop(Some(rect(11, 13, 781, 582))));
            if marked {
                redact_step(&mut s, redaction(20.0));
            }
            let expected = s.flattened().unwrap();
            let first = s.clipboard_picture(None).unwrap();
            let second = s.clipboard_picture(None).unwrap();
            if w == 800 {
                assert!(matches!(first, row_copy::Source::Direct(_)));
            } else {
                assert!(matches!(first, row_copy::Source::Pending(_)));
            }
            assert!(s.shared_output.building.ready().is_none());

            // A later edit cannot change either request.
            assert!(s.markup.doc.undo());
            let (send, receive) = std::sync::mpsc::channel();
            for picture in [first, second] {
                let send = send.clone();
                s.row_copies.submit(picture, move |pixels| {
                    send.send((pixels, std::thread::current().id())).unwrap();
                });
            }
            s.row_copies.finish();
            let (a, worker) = receive.try_recv().unwrap();
            let (b, _) = receive.try_recv().unwrap();
            match (&a, &b) {
                (SaveInput::Rows(a), SaveInput::Rows(b)) => assert!(Arc::ptr_eq(a, b)),
                (SaveInput::Ready(a), SaveInput::Ready(b)) => {
                    assert_ne!(worker, std::thread::current().id());
                    assert!(Arc::ptr_eq(a, b));
                }
                _ => panic!("the same requests used different pictures"),
            }
            assert_eq!(copy_pixels(a), expected);
        }
    }

    #[test]
    fn manual_copy_finishes_the_same_read_once_with_its_own_ticket() {
        thread_local! {
            static SENT: Cell<Option<ClipTicket>> = const { Cell::new(None) };
        }
        let e = auto_copying();
        let mut s = e.state.borrow_mut();
        s.copy_image = |b, ticket, done| {
            SENT.set(Some(ticket));
            keep_image(b, ticket, done);
        };
        let before = s.renderer.copies().1;
        redact_step(&mut s, redaction(20.0));
        assert!(s.copy_back.is_some());
        s.copy_by_hand(false);
        s.poll_copy();
        assert_ne!(SENT.take().unwrap(), s.auto_ticket);
        assert!(s.copy_back.is_none());
        assert_eq!(s.auto, AutoCopy::default());
        let sent = pictures();
        assert_eq!(sent.len(), 1);
        assert_eq!(
            s.renderer.copies().1 - before,
            1,
            "read the same edit twice"
        );
        assert_eq!(*sent[0], *s.flattened().unwrap());
        assert_eq!(s.renderer.staging_textures(), 0);
    }

    #[test]
    fn plain_manual_copy_uses_the_original_even_with_a_saved_picture() {
        let e = auto_copying();
        let mut s = e.state.borrow_mut();
        let revision = s.markup.doc.revision();
        let duplicate = Arc::new((*s.picture).clone());
        s.shared_output.remember(revision, &duplicate);
        for pending in [false, true] {
            if pending {
                s.saved_copy = Some((revision, SaveInput::Ready(Arc::clone(&duplicate))));
            }
            let Some(row_copy::Source::Ready(input)) = s.clipboard_picture(None) else {
                panic!("expected the original picture");
            };
            assert!(s.saved_copy.is_none());
            assert!(Arc::ptr_eq(&input, &s.picture));
        }

        let image = s.image.take();
        assert!(s.copy_input(None).is_none());
        s.image = image;
        s.fail_flatten = true;
        assert!(s.copy_input(None).is_none());
    }

    #[test]
    fn manual_copy_reuses_saved_pixels_only_for_the_same_edit() {
        for changed in [true, false] {
            let e = held_auto_copying();
            let mut s = e.state.borrow_mut();
            redact_step(&mut s, redaction(20.0));
            assert!(s.copy_due);
            let revision = s.markup.doc.revision();
            let pixels = s.save_pixels(revision).unwrap();
            let held = Arc::downgrade(&pixels);
            s.saved_copy = Some((revision, SaveInput::Ready(pixels)));
            if changed {
                assert!(s.markup.doc.set_crop(Some(rect(5, 6, 125, 160))));
            }
            s.copy_by_hand(false);
            s.fire_held_copy(true);
            assert!(!s.copy_due && s.saved_copy.is_none());
            let sent = pictures();
            assert_eq!(sent.len(), 1);
            assert_eq!(*sent[0], *s.flattened().unwrap());
            assert_eq!(
                held.upgrade().is_some_and(|p| Arc::ptr_eq(&p, &sent[0])),
                !changed
            );
        }
    }

    #[test]
    fn manual_copy_repaints_after_a_different_or_missing_read_back() {
        for changed in [false, true] {
            let e = auto_copying();
            let mut s = e.state.borrow_mut();
            redact_step(&mut s, redaction(20.0));
            if changed {
                assert!(s.markup.doc.set_crop(Some(rect(10, 10, 140, 180))));
            } else {
                let (_, read) = s.copy_back.as_mut().unwrap();
                assert!(read.wait().unwrap().is_some());
            }
            s.copy_by_hand(false);
            s.poll_copy();
            let sent = pictures();
            assert_eq!(sent.len(), 1);
            assert_eq!(*sent[0], *s.flattened().unwrap());
            assert_eq!(s.auto, AutoCopy::default());
            assert!(s.copy_back.is_none());
        }
    }

    #[test]
    fn a_save_can_finish_the_automatic_read_back_only_for_its_edit() {
        let r = Renderer::new(snip_render::Backend::Software).unwrap();
        for size in [Size { w: 132, h: 148 }, Size { w: 132, h: 18_023 }] {
            let picture = Arc::new(Bitmap::new(size));
            let image = r.image_of(&picture).unwrap();
            let mut doc = snip_draw::Document::new(size);
            doc.add(snip_draw::Object::Redaction(snip_draw::Redaction {
                rect: redaction(20.0),
            }));
            let origin = Point { x: 0, y: 0 };
            let out = Region::Rect(rect(0, 0, 132, size.h as i32));
            let before = r.copies().1;
            let make = |doc: &snip_draw::Document| {
                let work =
                    start_flatten_image(&r, &picture, &image, doc, origin, &out, None).unwrap();
                (doc.revision(), work)
            };
            let mut pending = make(&doc);
            let mut shared = SharedOutput::default();
            assert!(doc.set_crop(Some(rect(5, 6, 62, 70))));
            assert!(
                shared
                    .finish_read_back(doc.revision(), &mut pending)
                    .unwrap()
                    .is_none()
            );
            assert!(doc.undo());
            let pixels = shared
                .finish_read_back(doc.revision(), &mut pending)
                .unwrap()
                .unwrap();
            assert_eq!(pixels.size, size);
            assert_eq!(pixels.pixel(30, 40), Some([0, 0, 0, 255]));
            assert_eq!(r.copies().1 - before, 1, "read the same edit twice");
            assert!(
                pending.1.wait().unwrap().is_none(),
                "read-back still pending"
            );
            assert!(Arc::ptr_eq(&pixels, &shared.get(doc.revision()).unwrap()));
            drop(pending);
            drop(pixels);
            assert_eq!(r.staging_textures(), 0);
            assert!(shared.get(doc.revision()).is_none());
            if size.h > 16_384 {
                let mut stuck = make(&doc);
                stuck.1.hang_for_tests();
                assert!(shared.finish_read_back(doc.revision(), &mut stuck).is_err());
                assert!(shared.get(doc.revision()).is_none());
            }
        }
    }

    #[test]
    fn a_save_lends_its_changed_rows_only_to_copies_of_the_same_edit() {
        let size = Size { w: 70, h: 90 };
        let source = Arc::new(Bitmap::new(size));
        let crop = rect(9, 8, 66, 79);
        let rows = rect(9, 15, 66, 31);
        let mut mark = Bitmap::new(rows.size());
        mark.bgra.fill(255);
        let edited = Arc::new(
            snip_output::save::EditedPicture::new(Arc::clone(&source), crop, vec![(rows, mark)])
                .unwrap(),
        );
        let mut shared = SharedOutput::default();
        shared.remember_rows(7, &edited);
        assert!(shared.get(8).is_none());
        assert_eq!(Arc::strong_count(&edited), 1);
        assert!(matches!(shared.for_save(7),Some(SaveInput::Rows(p)) if Arc::ptr_eq(&p,&edited)));
        let pixels = shared.get(7).unwrap();
        assert_eq!(pixels.size, crop.size());
        assert_eq!(pixels.pixel(2, 6), Some([0; 4]));
        assert_eq!(pixels.pixel(2, 7), Some([255; 4]));
        assert!(Arc::ptr_eq(&pixels, &shared.get(7).unwrap()));
        drop(edited);
        assert_eq!(Arc::strong_count(&source), 1);
        assert!(Arc::ptr_eq(&pixels, &shared.get(7).unwrap()));
        drop(pixels);
        assert!(shared.for_save(7).is_none());
    }

    #[test]
    fn output_pixels_are_shared_only_while_owned_and_for_the_exact_edit() {
        let size = Size { w: 70, h: 60 };
        let mut doc = snip_draw::Document::new(size);
        let mark = |x| snip_draw::Object::Redaction(snip_draw::Redaction { rect: redaction(x) });
        let id = doc.add(mark(2.0));
        let mut shared = SharedOutput::default();
        let pixels = Arc::new(Bitmap::new(size));
        let first = doc.revision();
        shared.remember(first, &pixels);
        assert_eq!(Arc::strong_count(&pixels), 1);
        doc.mark_saved();
        assert!(Arc::ptr_eq(&pixels, &shared.get(doc.revision()).unwrap()));
        assert!(doc.set_crop(Some(rect(1, 2, 60, 53))));
        assert!(shared.get(doc.revision()).is_none());
        assert!(doc.undo());
        assert!(Arc::ptr_eq(&pixels, &shared.get(doc.revision()).unwrap()));
        assert!(doc.replace_again(id, mark(7.0)));
        assert!(shared.get(doc.revision()).is_none());
        shared.remember(doc.revision(), &pixels);
        assert!(doc.replace_again(id, mark(12.0)));
        assert!(shared.get(doc.revision()).is_none());
        drop(pixels);
        assert!(shared.get(shared.revision).is_none());
    }

    fn redaction(left: f32) -> RectF {
        RectF {
            left,
            top: 30.0,
            right: left + 40.0,
            bottom: 70.0,
        }
    }

    #[test]
    fn only_a_plain_editor_picture_can_go_out_without_copying_pixels() {
        let e = auto_copying();
        let mut s = e.state.borrow_mut();
        assert!(Arc::ptr_eq(&s.flattened().unwrap(), &s.picture));

        assert!(s.markup.doc.set_crop(Some(rect(10, 10, 250, 180))));
        let cropped = s.flattened().unwrap();
        assert_eq!(cropped.size, Size { w: 240, h: 170 });
        assert_eq!(cropped.pixel(0, 0), s.picture.pixel(10, 10));
        assert!(s.markup.doc.undo());

        redact_step(&mut s, redaction(20.0));
        s.markup.doc.mark_saved();
        assert_eq!(s.flattened().unwrap().pixel(30, 40), Some([0, 0, 0, 0xff]));
        assert!(s.copy_back.is_some());
        // Undo before the redaction's read-back finishes. Only the original goes out.
        assert!(s.markup.doc.undo());
        s.auto.note(Effect::Changed);
        s.after_message();
        assert!(s.copy_back.is_none());
        let sent = pictures();
        assert_eq!(sent.len(), 1);
        assert!(Arc::ptr_eq(&sent[0], &s.picture));
    }

    #[test]
    fn the_automatic_copy_reaches_the_clipboard_later_with_the_flattened_pixels() {
        let e = auto_copying();
        let mut s = e.state.borrow_mut();
        assert!(s.markup.doc.set_crop(Some(rect(10, 10, 250, 180))));
        redact_step(&mut s, redaction(20.0));
        assert!(s.copy_back.is_some(), "on its way, not waited for");
        assert_eq!(s.renderer.staging_textures(), 1);
        assert!(pictures().is_empty());
        poll_until_sent(&mut s);
        let sent = pictures();
        assert_eq!(sent.len(), 1);
        // The pixels the copy waited for before: the same flattening, read back at once.
        assert_eq!(*sent[0], *s.flattened().unwrap());
        assert_eq!(
            sent[0].pixel(20, 30),
            Some([0, 0, 0, 0xff]),
            "the redaction"
        );
        assert_eq!(
            s.renderer.staging_textures(),
            0,
            "no staging texture is kept once the pixels are delivered"
        );
    }

    /// Withhold clipboard answers while the editor keeps taking input.
    #[test]
    fn text_copy_can_cancel_only_the_picture_waiting_at_the_click() {
        thread_local! {
            static REPLY: RefCell<Option<crate::win_input::TextAnswer>> = const { RefCell::new(None) };
        }
        for (ok, edited, left) in [
            (true, false, false),
            (false, false, false),
            (true, true, false),
            (true, false, true),
        ] {
            let e = editor_with_text(pattern(300, 200));
            e.set_auto_copy(true);
            let mut s = e.state.borrow_mut();
            redact_step(&mut s, redaction(20.0));
            s.copy_text = |text, reply| {
                assert_eq!(text, "copied words");
                REPLY.with_borrow_mut(|r| *r = Some(reply));
            };
            s.markup.set_scan_text(true);
            assert!(s.markup.scan_text_on());
            s.copy_words("copied words");
            assert!(s.copy_due && s.toast.is_none());
            if edited {
                redact_step(&mut s, redaction(120.0));
            }
            if left {
                s.leave_scan_text();
                s.markup.set_scan_text(true);
            }
            REPLY.take().unwrap()(ok);
            s.read_answers(false);
            assert_eq!(s.copy_due, !ok || edited);
            assert_eq!(s.toast.is_some(), ok && !left);
            assert!(s.copying_text.is_none());
        }
    }

    /// Text copied from the editor, or the automatic copy turned off, while a step's picture
    /// is still on the graphics card: that picture never comes.
    #[test]
    fn a_picture_on_its_way_gives_way_to_a_newer_copy_and_to_the_switch() {
        for off in [false, true] {
            let e = auto_copying();
            e.state.borrow_mut().copy_text = |_, answer| answer(true);
            redact_step(&mut e.state.borrow_mut(), redaction(20.0));
            assert!(e.state.borrow().copy_back.is_some());
            if off {
                e.set_auto_copy(false);
            } else {
                e.state.borrow_mut().copy_words("newer");
            }
            let mut s = e.state.borrow_mut();
            poll_until_sent(&mut s);
            assert!(pictures().is_empty(), "off: {off}");
            assert_eq!(s.auto, AutoCopy::default(), "off: {off}");
        }
    }

    #[test]
    fn a_newer_step_replaces_a_copy_still_on_the_graphics_card() {
        let e = auto_copying();
        let mut s = e.state.borrow_mut();
        redact_step(&mut s, redaction(20.0));
        let first = s.flattened().unwrap();
        assert!(s.copy_back.is_some());
        redact_step(&mut s, redaction(120.0));
        poll_until_sent(&mut s);
        let sent = pictures();
        assert_eq!(sent.len(), 1, "the older picture never comes");
        assert_eq!(*sent[0], *s.flattened().unwrap());
        assert_ne!(*sent[0], *first);
        // Nothing more follows: the clipboard's answer lets the next step go.
        for _ in 0..3 {
            s.poll_copy();
        }
        assert!(pictures().is_empty());
    }

    #[test]
    fn closing_or_losing_the_device_drops_a_copy_on_its_way() {
        let e = auto_copying();
        {
            let mut s = e.state.borrow_mut();
            redact_step(&mut s, redaction(20.0));
            assert!(s.copy_back.is_some());
            // Lost: the copy never comes, and the next step copies again.
            s.renderer.simulate_device_lost();
            s.poll_copy();
            assert!(s.copy_back.is_none());
            assert_eq!(s.auto, AutoCopy::default(), "no copy waits for an answer");
            assert!(s.recover());
            redact_step(&mut s, redaction(120.0));
            assert!(s.copy_back.is_some());
            // Saved, so closing asks nothing. Closed straight away: a message would first
            // take the picture should the graphics card be done.
            s.markup.doc.mark_saved();
            s.close_asked(false);
            assert!(s.copy_back.is_none());
            assert_eq!(s.renderer.staging_textures(), 0);
        }
        assert!(!e.is_open());
        pump();
        std::thread::sleep(Duration::from_millis(50));
        pump();
        assert!(
            pictures().is_empty(),
            "nothing reaches the clipboard after closing"
        );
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

    /// Clicks Scan text: the job the stand-in recogniser got, and where its result goes.
    fn scan(e: &Editor) -> (snip_ocr::Job, Reply) {
        click(e, ControlId::ScanText);
        JOBS.with(|j| j.borrow_mut().pop())
            .expect("Scan text started a scan")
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

    /// Words of one line in the scanned picture's pixels, each 50 by 20 at `(x, y)`.
    fn words_at(words: &[(&str, f32, f32)]) -> snip_text::Recognised {
        snip_text::Recognised {
            lines: vec![snip_text::Line {
                words: words
                    .iter()
                    .map(|&(text, x, y)| snip_text::Word {
                        text: text.to_owned(),
                        height: None,
                        rect: RectF {
                            left: x,
                            top: y,
                            right: x + 50.0,
                            bottom: y + 20.0,
                        },
                    })
                    .collect(),
            }],
        }
    }

    fn hello_world() -> snip_text::Recognised {
        words_at(&[("Hello", 10.0, 10.0), ("world", 70.0, 10.0)])
    }

    #[test]
    fn a_scan_after_a_crop_reads_the_cropped_picture_and_its_words_lie_there() {
        let picture = pattern(400, 300);
        let e = editor_with_text(Arc::clone(&picture));
        {
            let mut s = e.state.borrow_mut();
            assert!(s.markup.doc.set_crop(Some(rect(100, 50, 300, 250))));
            s.fit();
        }
        let (job, reply) = scan(&e);
        // The editor's own picture goes, not a copy, with the crop to read.
        assert!(Arc::ptr_eq(&job.picture, &picture));
        assert_eq!(job.crop, Some(rect(100, 50, 300, 250)));
        let part = job.part().unwrap();
        assert_eq!(part.size, Size { w: 200, h: 200 });
        assert_eq!(part.pixel(0, 0), picture.pixel(100, 50));
        assert_eq!(part.pixel(199, 199), picture.pixel(299, 249));
        answer(&job, reply, hello_world(), Vec::new());
        // "Hello" lies at 10,10 of the cropped picture: 110,60 of the whole.
        click_at(&e, over(&e, 130.0, 70.0));
        key(&e, EditorKey::Copy);
        assert_eq!(copied(), vec!["Hello".to_owned()]);
        // Zoomed in, the words follow: "world" is where the zoom shows it.
        key(&e, EditorKey::ZoomIn);
        key(&e, EditorKey::ZoomIn);
        click_at(&e, over(&e, 190.0, 70.0));
        key(&e, EditorKey::Copy);
        assert_eq!(copied(), vec!["world".to_owned()]);
        assert_eq!(images(), 0);
    }

    /// Scan text's glow shows only once a scan has run for 167 ms, round the picture, and
    /// fades out over the words; a scan answered sooner never shows it.
    #[test]
    fn a_slow_scan_glows_round_the_picture_and_a_quick_one_never_does() {
        let e = animated_editor_with_text(true);
        let (job, reply) = scan(&e);
        let started = {
            let s = e.state.borrow();
            let (started, fading) = s.scan_glow.expect("a scan runs");
            assert!(fading.is_none());
            assert!(s.glow_at(started + Duration::from_millis(160)).is_none());
            assert!(s.glow_at(started + snip_render::SCAN_GLOW_DELAY).is_some());
            started
        };
        // Answered late, 300 ms on by the frames' clock: the glow fades out over the words.
        e.state.borrow_mut().frame_clock = Some(started + Duration::from_millis(300));
        answer(&job, reply, hello_world(), Vec::new());
        let s = e.state.borrow();
        let (_, fading) = s.scan_glow.expect("fading out");
        let fading = fading.unwrap();
        assert!(s.glow_at(fading).is_some());
        assert!(s.glow_at(fading + snip_render::GLOW_FADE).is_none());
        drop(s);
        // A quick scan: answered at once, nothing glows.
        let e = animated_editor_with_text(true);
        e.state.borrow_mut().frame_clock = Some(started);
        let (job, reply) = scan(&e);
        answer(&job, reply, hello_world(), Vec::new());
        assert!(e.state.borrow().scan_glow.is_none());
    }

    #[test]
    fn a_scan_result_after_the_window_closed_is_dropped_without_touching_it() {
        let e = editor_with_text(pattern(400, 300));
        let (job, reply) = scan(&e);
        assert_eq!(
            *e.state.borrow().text.state(),
            TextState::Running { token: job.token }
        );
        send(&e, WM_CLOSE, 0, Point { x: 0, y: 0 });
        assert!(!e.is_open());
        assert_eq!(*e.state.borrow().text.state(), TextState::Off);
        answer(&job, reply, hello_world(), Vec::new());
        let s = e.state.borrow();
        assert_eq!(*s.text.state(), TextState::Off);
        // Never read: no message reaches the closed window.
        assert_eq!(s.answers.texts.lock().unwrap().len(), 1);
        assert!(s.toast.is_none());
        assert!(s.scan.part.is_none());
    }

    #[test]
    fn ctrl_c_with_words_selected_copies_their_text_and_not_the_picture() {
        let e = editor_with_text(pattern(400, 300));
        let (job, reply) = scan(&e);
        answer(&job, reply, hello_world(), Vec::new());
        // A drag from "Hello" to "world" selects both.
        let (from, to) = (over(&e, 20.0, 20.0), over(&e, 100.0, 22.0));
        send(&e, WM_LBUTTONDOWN, MK_LBUTTON, from);
        send(&e, WM_MOUSEMOVE, MK_LBUTTON, to);
        send(&e, WM_LBUTTONUP, 0, to);
        key(&e, EditorKey::Copy);
        assert_eq!(copied(), vec!["Hello world".to_owned()]);
        assert_eq!(images(), 0);
        assert_eq!(e.toast(), Some(as_toast("Text copied")));
        // Copy all text, Ctrl+A then Copy selected text: the same.
        click(&e, ControlId::CopyAllText);
        click_at(&e, over(&e, 20.0, 20.0));
        key(&e, EditorKey::SelectAll);
        click(&e, ControlId::CopySelectedText);
        assert_eq!(copied(), vec!["Hello world".to_owned(); 2]);
        // With no word selected, Ctrl+C copies the picture, and the words go.
        click_at(&e, over(&e, 300.0, 200.0));
        key(&e, EditorKey::Copy);
        assert!(copied().is_empty());
        assert_eq!(images(), 1);
        assert_eq!(*e.state.borrow().text.state(), TextState::Off);
        assert!(e.is_open());
    }

    #[test]
    fn a_selection_dragged_down_a_line_repaints_that_line_not_the_canvas() {
        let e = editor_with_text(pattern(400, 300));
        let (job, reply) = scan(&e);
        // Four lines of three words, 30 px apart.
        let lines = (0..4)
            .map(|line| {
                let y = 10.0 + line as f32 * 30.0;
                words_at(&[("one", 10.0, y), ("two", 70.0, y), ("six", 130.0, y)])
                    .lines
                    .remove(0)
            })
            .collect();
        answer(&job, reply, snip_text::Recognised { lines }, Vec::new());
        send(&e, WM_LBUTTONDOWN, MK_LBUTTON, over(&e, 20.0, 20.0));
        send(&e, WM_MOUSEMOVE, MK_LBUTTON, over(&e, 170.0, 50.0));
        {
            // Nothing else changes meanwhile: the toast saying how to select words goes, and
            // what waits to be painted is dropped.
            let mut s = e.state.borrow_mut();
            s.toast = None;
            s.schedule();
            s.parts.clear();
        }
        // Down to the last word of line 3: only that line's highlights change.
        send(&e, WM_MOUSEMOVE, MK_LBUTTON, over(&e, 170.0, 80.0));
        let (canvas, parts) = {
            let s = e.state.borrow();
            (s.canvas(), s.scheduled.clone())
        };
        let parts = parts.expect("parts, not the whole window");
        let (a, z) = (over(&e, 10.0, 70.0), over(&e, 180.0, 90.0));
        let band = Rect {
            left: a.x - 8,
            top: a.y - 8,
            right: z.x + 8,
            bottom: z.y + 8,
        };
        assert!(!parts.is_empty());
        for r in &parts {
            assert_ne!(*r, canvas);
            assert_eq!(r.intersect(&band), Some(*r), "{r:?} outside {band:?}");
        }
        send(&e, WM_LBUTTONUP, 0, over(&e, 170.0, 80.0));
    }

    #[test]
    fn in_scan_text_mode_a_right_click_on_a_word_opens_the_text_menu() {
        let e = editor_with_text(pattern(400, 300));
        let (job, reply) = scan(&e);
        answer(&job, reply, hello_world(), Vec::new());
        send(&e, WM_RBUTTONUP, 0, over(&e, 90.0, 20.0));
        assert_eq!(
            e.flyout(),
            Some(FlyoutKind::TextMenu(snip_render::TextMenuKind::Word))
        );
        click(&e, ControlId::TextMenu(TextMenuItem::CopyText));
        assert_eq!(copied(), vec!["world".to_owned()]);
        assert_eq!(e.flyout(), None);
        // Off the words, the editor's own menu.
        send(&e, WM_RBUTTONUP, 0, over(&e, 300.0, 200.0));
        assert!(matches!(e.flyout(), Some(FlyoutKind::Context { .. })));
    }

    /// The drawing's redactions, in picture pixels.
    fn redactions(e: &Editor) -> Vec<RectF> {
        crate::text_actions::redacted_rects(&e.state.borrow().markup.doc, Point { x: 0, y: 0 })
    }

    #[test]
    fn quick_redact_waits_for_the_scan_and_the_redactions_can_be_removed() {
        let e = editor_with_text(pattern(400, 300));
        let (job, reply) = scan(&e);
        // Clicked while the scan runs: applied when its result comes.
        click(&e, ControlId::QuickRedact);
        assert!(redactions(&e).is_empty());
        let words = words_at(&[("Mail", 10.0, 10.0), ("anna@example.com", 70.0, 10.0)]);
        answer(&job, reply, words, Vec::new());
        let boxed = RectF {
            left: 68.0,
            top: 8.0,
            right: 122.0,
            bottom: 32.0,
        };
        assert_eq!(redactions(&e), vec![boxed]);
        assert_eq!(e.toast(), Some(as_toast("1 email redacted.")));
        click(&e, ControlId::CopyAllText);
        assert_eq!(copied(), vec!["Mail [REDACTED]".to_owned()]);
        // A right-click on the box: Remove redaction.
        send(&e, WM_RBUTTONUP, 0, over(&e, 90.0, 20.0));
        click(&e, ControlId::TextMenu(TextMenuItem::RemoveRedaction));
        assert!(redactions(&e).is_empty());
        assert_eq!(e.toast(), Some(as_toast(snip_text::SELECTION_UNREDACTED)));
        // Redact text on the word under a right-click.
        send(&e, WM_RBUTTONUP, 0, over(&e, 90.0, 20.0));
        click(&e, ControlId::TextMenu(TextMenuItem::RedactText));
        assert_eq!(redactions(&e), vec![boxed]);
        assert_eq!(e.toast(), Some(as_toast(snip_text::SELECTION_REDACTED)));
        // The chevron's flyout: Remove all redactions.
        click(&e, ControlId::RedactOptions);
        assert_eq!(
            e.flyout(),
            Some(FlyoutKind::Redact {
                emails: true,
                phones: true
            })
        );
        click(&e, ControlId::RemoveAllRedactions);
        assert!(redactions(&e).is_empty());
        assert_eq!(e.toast(), Some(as_toast(snip_text::ALL_REDACTIONS_REMOVED)));
        assert_eq!(e.flyout(), None);
        assert!(e.is_open());
    }

    fn line_over_mail() -> snip_draw::Object {
        snip_draw::Object::Stroke(snip_draw::Stroke {
            points: vec![PointF { x: 65.0, y: 20.0 }, PointF { x: 125.0, y: 20.0 }].into(),
            color: snip_draw::Color {
                a: 255,
                ..snip_draw::Color::default()
            },
            width: 12.0,
            highlighter: false,
        })
    }

    /// A thick pen line hides the word and the code under it, until the settings' switch is
    /// turned off in the open window; a black box hides them either way.
    #[test]
    fn the_pen_lines_switch_works_in_an_open_editor() {
        let e = editor_with_text(pattern(400, 300));
        let (job, reply) = scan(&e);
        e.state.borrow_mut().markup.doc.add(line_over_mail());
        let code = snip_ocr::QrHit {
            text: "https://example.com/".into(),
            rect: rect(75, 12, 91, 28),
        };
        answer(&job, reply, mail_words(), vec![code]);
        let copies = |want: &str, chips: usize| {
            click(&e, ControlId::CopyAllText);
            assert_eq!(copied(), vec![want.to_owned()]);
            let mut s = e.state.borrow_mut();
            s.place_chips();
            assert_eq!(s.scan.chips.len(), chips, "{want}");
        };
        copies("Mail [REDACTED]", 0);
        e.set_pen_hides(false);
        copies("Mail anna@example.com", 1);
        e.set_pen_hides(true);
        copies("Mail [REDACTED]", 0);
        e.set_pen_hides(false);
        click(&e, ControlId::QuickRedact);
        copies("Mail [REDACTED]", 0);
    }

    fn mail_words() -> snip_text::Recognised {
        words_at(&[("Mail", 10.0, 10.0), ("anna@example.com", 70.0, 10.0)])
    }

    /// Ctrl+C copied the picture, and no text.
    fn ctrl_c_copies_the_picture(e: &Editor, what: &str) {
        key(e, EditorKey::Copy);
        assert_eq!(images(), 1, "{what}");
        assert!(copied().is_empty(), "{what}");
    }

    #[test]
    fn ctrl_c_after_redact_text_copies_the_picture() {
        let e = editor_with_text(pattern(400, 300));
        let (job, reply) = scan(&e);
        answer(&job, reply, hello_world(), Vec::new());
        send(&e, WM_RBUTTONUP, 0, over(&e, 90.0, 20.0));
        click(&e, ControlId::TextMenu(TextMenuItem::RedactText));
        assert_eq!(redactions(&e).len(), 1);
        ctrl_c_copies_the_picture(&e, "Redact text");
    }

    #[test]
    fn ctrl_c_after_quick_redact_copies_the_picture() {
        // At once, with every word selected; and when the scan it waited for lands.
        for waits in [false, true] {
            let e = editor_with_text(pattern(400, 300));
            let (job, reply) = scan(&e);
            if waits {
                click(&e, ControlId::QuickRedact);
                answer(&job, reply, mail_words(), Vec::new());
            } else {
                answer(&job, reply, mail_words(), Vec::new());
                key(&e, EditorKey::SelectAll);
                click(&e, ControlId::QuickRedact);
            }
            assert_eq!(redactions(&e).len(), 1, "waits {waits}");
            ctrl_c_copies_the_picture(&e, if waits { "waits" } else { "at once" });
        }
    }

    #[test]
    fn an_earlier_picture_confirmation_cannot_replace_text_copied() {
        thread_local! {
            static PICTURE: RefCell<Option<crate::app::CopyDone>> = const { RefCell::new(None) };
        }
        for late in [false, true] {
            let e = editor_with_text(pattern(400, 300));
            {
                let mut s = e.state.borrow_mut();
                s.copy_image = |_, _, done| PICTURE.with_borrow_mut(|p| *p = Some(done));
                s.copy_by_hand(false);
                s.markup.set_scan_text(true);
                s.copy_text = |_, answer| answer(true);
                // The clipboard thread can have answered already, or a PNG
                // worker can deliver its reply after the newer text is copied.
                let picture_done = || PICTURE.with_borrow_mut(Option::take).unwrap()(Ok(()));
                if !late {
                    picture_done();
                }
                s.copy_words("later");
                if late {
                    picture_done();
                }
                s.read_answers(false);
            }
            assert_eq!(e.toast(), Some(as_toast("Text copied")));
        }
    }

    #[test]
    fn every_text_copy_says_text_copied() {
        let e = editor_with_text(pattern(400, 300));
        let (job, reply) = scan(&e);
        answer(&job, reply, hello_world(), Vec::new());
        let says = |what: &str| {
            assert_eq!(copied().len(), 1, "{what}");
            assert_eq!(e.toast(), Some(as_toast("Text copied")), "{what}");
            e.state.borrow_mut().toast = None;
        };
        key(&e, EditorKey::SelectAll);
        key(&e, EditorKey::Copy);
        says("Ctrl+C");
        click(&e, ControlId::CopySelectedText);
        says("Copy selected text");
        click(&e, ControlId::CopyAllText);
        says("Copy all text");
        send(&e, WM_RBUTTONUP, 0, over(&e, 90.0, 20.0));
        click(&e, ControlId::TextMenu(TextMenuItem::CopyText));
        says("Copy text");
        assert_eq!(images(), 0);
    }

    #[test]
    fn a_scan_with_words_says_how_to_select_them_but_not_one_quick_redact_started() {
        let e = editor_with_text(pattern(400, 300));
        let (job, reply) = scan(&e);
        answer(&job, reply, hello_world(), Vec::new());
        assert_eq!(e.toast(), Some(as_toast(DRAG_TO_SELECT)));
        // Quick redact with no scan yet (Scan text mode with none run): its own message.
        let e = editor_with_text(pattern(400, 300));
        e.state.borrow_mut().markup.set_scan_text(true);
        click(&e, ControlId::QuickRedact);
        let (job, reply) = JOBS
            .with(|j| j.borrow_mut().pop())
            .expect("Quick redact started a scan");
        answer(&job, reply, hello_world(), Vec::new());
        assert_eq!(e.toast(), Some(as_toast(snip_text::NOTHING_TO_REDACT)));
    }

    #[test]
    fn a_scan_that_finds_nothing_shows_the_shared_toast_under_the_command_row() {
        let e = editor_with_text(pattern(400, 300));
        let (job, reply) = scan(&e);
        answer(&job, reply, snip_text::Recognised::default(), Vec::new());
        assert_eq!(e.toast(), Some(as_toast(snip_text::NO_TEXT_OR_QR)));
        let s = e.state.borrow();
        let toast = s.toast_shown().unwrap();
        // The overlay's toast, a note, 8 DIPs under the row, centred over the canvas.
        assert_eq!(toast.message.kind, ToastKind::Note);
        let canvas = s.canvas();
        assert_eq!(toast.anchor.bar.bottom, canvas.top);
        assert_eq!(toast.anchor.side, ToastSide::Below);
        assert_eq!(toast.rest.top, canvas.top + s.px(8.0));
        let centre = toast.rest.left + toast.rest.right - canvas.left - canvas.right;
        assert!(centre.abs() <= 1);
    }

    #[test]
    fn scan_text_clicked_again_turns_the_mode_off_and_a_third_click_shows_the_words_again() {
        let e = editor_with_text(pattern(400, 300));
        let (job, reply) = scan(&e);
        answer(&job, reply, hello_world(), Vec::new());
        key(&e, EditorKey::SelectAll);
        click(&e, ControlId::ScanText);
        assert!(!e.state.borrow().markup.scan_text_on());
        assert!(e.control_rect(ControlId::CopyAllText).is_none());
        assert!(matches!(
            *e.state.borrow().text.state(),
            TextState::Ready { .. }
        ));
        click(&e, ControlId::ScanText);
        assert!(e.state.borrow().markup.scan_text_on());
        // One scan in all: the stand-in recogniser got no second job.
        assert_eq!(JOBS.with(|j| j.borrow().len()), 0);
        click(&e, ControlId::CopyAllText);
        assert_eq!(copied(), vec!["Hello world".to_owned()]);
        ctrl_c_copies_the_picture(&e, "after the third click");
    }

    #[test]
    fn a_qr_only_scan_shows_just_the_chip_below_the_picture() {
        let e = editor_with_text(pattern(160, 160));
        let (job, reply) = scan(&e);
        let code = QrHit {
            text: "https://example.com".into(),
            rect: rect(10, 10, 150, 150),
        };
        answer(&job, reply, Recognised::default(), vec![code]);
        assert_eq!(e.toast(), None);
        let s = e.state.borrow();
        let chip = s.shown_chips()[0].rect;
        let picture = outer_px(s.shown());
        assert_eq!(chip.top, picture.bottom + s.px(8.0));
        assert!((centre(chip).x - centre(picture).x).abs() <= 1);
        assert_eq!(chip.intersect(&s.canvas()), Some(chip));
    }

    #[test]
    fn scan_chip_actions_stay_live_when_the_code_fills_the_canvas() {
        let e = editor_with_text(pattern(160, 160));
        let (job, reply) = scan(&e);
        let code = QrHit {
            text: "https://example.com".into(),
            rect: rect(0, 0, 160, 160),
        };
        answer(&job, reply, Recognised::default(), vec![code]);
        let mut s = e.state.borrow_mut();
        let (client, zoom, pan) = (s.client, s.zoom, s.pan);
        // A view occupied entirely by the code, then back to the original view.
        s.client = Size { w: 800, h: 500 };
        s.zoom.factor = 8.0;
        s.pan = PointF::default();
        s.place_chips();
        let chip = &s.shown_chips()[0];
        assert_eq!(chip.rect.intersect(&s.canvas()), Some(chip.rect));
        assert_eq!(chip.rect.top, s.canvas().top);
        let open = centre(chip.primary.as_ref().unwrap().rect);
        let copy = centre(chip.copy.rect);
        drop(s);
        click_at(&e, open);
        assert_eq!(opened(), vec!["https://example.com".to_owned()]);
        click_at(&e, copy);
        assert_eq!(copied(), vec!["https://example.com".to_owned()]);
        let mut s = e.state.borrow_mut();
        (s.client, s.zoom, s.pan) = (client, zoom, pan);
        s.place_chips();
        let copy = centre(s.shown_chips()[0].copy.rect);
        drop(s);
        click_at(&e, copy);
        assert_eq!(copied(), vec!["https://example.com".to_owned()]);
    }

    /// Codes read after the words get their chips when they come.
    #[test]
    fn chips_of_codes_that_come_late_show_when_they_come() {
        let e = editor_with_text(pattern(300, 240));
        let (job, reply) = scan(&e);
        reply(Done {
            token: job.token,
            text: Ok(words_at(&[("word", 10.0, 10.0)])),
            qr: Vec::new(),
        });
        pump();
        assert!(e.state.borrow().shown_chips().is_empty());
        reply(Done {
            token: job.token,
            text: Ok(snip_text::Recognised::default()),
            qr: vec![QrHit {
                text: "https://example.com/late".into(),
                rect: rect(100, 100, 200, 200),
            }],
        });
        pump();
        let s = e.state.borrow();
        assert_eq!(s.shown_chips().len(), 1);
        assert!(s.text.copy_all(&[]).is_some());
    }

    #[test]
    fn a_qr_result_keeps_a_recognition_error_and_misses_its_notice() {
        let e = editor_with_text(pattern(300, 240));
        let (job, reply) = scan(&e);
        reply(Done {
            token: job.token,
            text: Err(snip_ocr::OcrError::NoLanguage),
            qr: vec![QrHit {
                text: "hello".into(),
                rect: rect(10, 10, 290, 230),
            }],
        });
        pump();
        let s = e.state.borrow();
        let toast = s.toast_shown().unwrap();
        assert_eq!(toast.message.kind, ToastKind::Problem);
        assert!(s.shown_chips()[0].rect.intersect(&toast.rest).is_none());
    }

    #[test]
    fn a_link_codes_open_button_opens_it_and_the_editor_stays() {
        let e = editor_with_text(pattern(1200, 800));
        let (job, reply) = scan(&e);
        let code = QrHit {
            text: "https://example.com/menu".to_owned(),
            rect: rect(500, 100, 600, 200),
        };
        answer(&job, reply, snip_text::Recognised::default(), vec![code]);
        let chips = e.state.borrow().scan.chips.clone();
        assert_eq!(chips.len(), 1);
        // The fit margin is tight here, so the chip can use the picture below the code.
        let bottom = over(&e, 550.0, 200.0).y;
        let picture = outer_px(e.state.borrow().shown());
        assert!(chips[0].rect.top >= bottom, "{:?}", chips[0].rect);
        assert!(chips[0].rect.top <= picture.bottom + e.state.borrow().px(8.0));
        let primary = chips[0].primary.clone().unwrap();
        click_at(&e, centre(primary.rect));
        assert_eq!(opened(), vec!["https://example.com/menu".to_owned()]);
        assert!(e.is_open());
        click_at(&e, centre(chips[0].copy.rect));
        assert_eq!(copied(), vec!["https://example.com/menu".to_owned()]);
        // The chip confirms Copy with its own check.
        e.state.borrow_mut().schedule();
        assert_eq!(e.toast(), None);
        assert!(e.state.borrow().scan.chips[0].copy.copied);
        assert!(opened().is_empty());
    }

    #[test]
    fn a_queued_hover_waits_for_the_latest_cold_button() {
        let e = editor_with_text(pattern(400, 300));
        let pen = centre(e.control_rect(ControlId::Pen).unwrap());
        let next = centre(e.control_rect(ControlId::Highlighter).unwrap());
        let start = Instant::now();
        let hover = Duration::from_millis(400);
        let move_at = start + hover + Duration::from_millis(1);
        {
            let mut s = e.state.borrow_mut();
            s.hover_time_ms = 400;
            s.frame_clock = Some(start);
        }
        send(&e, WM_MOUSEMOVE, 0, pen);
        e.state.borrow_mut().frame_clock = Some(move_at);
        // A timer for Pen was already queued. Move to Highlighter before it is dispatched.
        send(&e, WM_MOUSEMOVE, 0, next);
        assert!(e.state.borrow().tooltip.is_none());
        let tick = || send(&e, WM_TIMER, TOOLTIP_TIMER, next);
        tick();
        assert!(e.state.borrow().tooltip.is_none());
        e.state.borrow_mut().frame_clock = Some(move_at + hover - Duration::from_millis(1));
        tick();
        assert!(e.state.borrow().tooltip.is_none());
        e.state.borrow_mut().frame_clock = Some(move_at + hover);
        tick();
        let s = e.state.borrow();
        assert!(s.tooltip.is_some());
        assert_eq!(s.resting, Some(TipTarget::Markup(ControlId::Highlighter)));
    }

    #[test]
    fn a_queued_hover_waits_again_after_leaving_to_the_picture() {
        let e = editor_with_text(pattern(400, 300));
        let pen = centre(e.control_rect(ControlId::Pen).unwrap());
        let picture = over(&e, 200.0, 150.0);
        let start = Instant::now();
        let hover = Duration::from_millis(400);
        let return_at = start + hover + Duration::from_millis(1);
        {
            let mut s = e.state.borrow_mut();
            s.hover_time_ms = 400;
            s.frame_clock = Some(start);
        }
        send(&e, WM_MOUSEMOVE, 0, pen);
        e.state.borrow_mut().frame_clock = Some(return_at);
        // Leave to the picture and return to Pen before the queued timer is dispatched.
        send(&e, WM_MOUSEMOVE, 0, picture);
        send(&e, WM_MOUSEMOVE, 0, pen);
        assert!(e.state.borrow().tooltip.is_none());
        let tick = || send(&e, WM_TIMER, TOOLTIP_TIMER, pen);
        // Failing to restart on an early tick must not skip the new wait.
        e.state.borrow_mut().fail_timer = Some(TOOLTIP_TIMER);
        tick();
        assert!(e.state.borrow().tooltip.is_none());
        e.state.borrow_mut().frame_clock = Some(return_at + hover - Duration::from_millis(1));
        tick();
        assert!(e.state.borrow().tooltip.is_none());
        e.state.borrow_mut().frame_clock = Some(return_at + hover);
        tick();
        assert!(e.state.borrow().tooltip.is_some());
        assert_eq!(
            e.state.borrow().resting,
            Some(TipTarget::Markup(ControlId::Pen))
        );

        // This time even arming the timer fails. A leftover tick after the
        // new hover time must not show a tip for which no timer was armed.
        send(&e, WM_MOUSEMOVE, 0, picture);
        send(&e, WM_MOUSEMOVE, 0, pen);
        e.state.borrow_mut().frame_clock = Some(return_at + hover + hover);
        tick();
        assert!(e.state.borrow().tooltip.is_none());
    }

    #[test]
    fn a_tooltip_showing_swaps_to_the_next_button_at_once() {
        // As on the overlay.
        let e = editor_with_text(pattern(400, 300));
        let tip = |e: &Editor| {
            e.state
                .borrow()
                .tooltip
                .as_ref()
                .map(|t| t.text.to_string())
        };
        let pen = centre(e.control_rect(ControlId::Pen).unwrap());
        let highlighter = centre(e.control_rect(ControlId::Highlighter).unwrap());
        send(&e, WM_MOUSEMOVE, 0, pen);
        assert_eq!(tip(&e), None);
        e.state.borrow_mut().show_tooltip();
        let first = tip(&e).expect("Pen's tooltip");
        send(&e, WM_MOUSEMOVE, 0, highlighter);
        let (shown, wanted) = {
            let s = e.state.borrow();
            let bar = s.markup.shown_toolbar().unwrap();
            let bounds = Rect {
                left: 0,
                top: 0,
                right: s.client.w as i32,
                bottom: s.client.h as i32,
            };
            (
                s.tooltip.clone(),
                tooltip_for(bar, ControlId::Highlighter, bounds),
            )
        };
        assert!(shown.is_some());
        assert_eq!(shown, wanted);
        assert_ne!(tip(&e), Some(first));
        // Off the toolbar it goes; back on a button, the hover time is waited again.
        send(&e, WM_MOUSEMOVE, 0, over(&e, 200.0, 150.0));
        assert_eq!(tip(&e), None);
        send(&e, WM_MOUSEMOVE, 0, pen);
        assert_eq!(tip(&e), None);
    }

    #[test]
    fn a_tooltip_never_covers_an_open_flyout() {
        let e = editor_with_text(pattern(400, 300));
        let tip = |id| {
            let at = centre(e.control_rect(id).unwrap());
            send(&e, WM_MOUSEMOVE, 0, at);
            let mut s = e.state.borrow_mut();
            s.show_tooltip();
            s.tooltip.clone()
        };
        assert!(tip(ControlId::Eraser).is_some());
        {
            let mut s = e.state.borrow_mut();
            s.click_toolbar(ControlId::Eraser, false);
            s.click_toolbar(ControlId::Eraser, false);
            assert!(s.markup.flyout.is_some());
        }
        assert_eq!(tip(ControlId::Eraser), None);
        assert_eq!(tip(ControlId::Highlighter), None);
        // One that has its own room still shows.
        let share = tip(ControlId::Share).unwrap();
        let s = e.state.borrow();
        let flyout = s.markup.flyout.as_ref().unwrap().rect;
        assert_eq!(share.rect.intersect(&flyout), None);
    }

    /// A hidden editor on `picture`, its flyouts and toast acrylic, with Windows'
    /// "Animation effects" as `animations`.
    fn acrylic_editor(picture: Arc<Bitmap>, animations: bool) -> Editor {
        snip_win::set_dpi_awareness().unwrap();
        Editor::open_with(
            picture,
            None,
            EditorOptions {
                show: false,
                auto_copy: false,
                acrylic: Some(true),
                animations: Some(animations),
                ..EditorOptions::default()
            },
        )
        .unwrap()
    }

    /// The toast's clock moved back by `by`, as if it had appeared (and was dismissed)
    /// that much earlier.
    fn toast_earlier(e: &Editor, by: Duration) {
        let mut s = e.state.borrow_mut();
        let t = s.toast.as_mut().unwrap();
        t.since -= by;
        t.dismissed = t.dismissed.map(|d| d - by);
    }

    /// A pen stroke from `a` to `b`, window pixels.
    fn stroke(e: &Editor, a: Point, b: Point) {
        send(e, WM_LBUTTONDOWN, MK_LBUTTON, a);
        send(e, WM_MOUSEMOVE, MK_LBUTTON, b);
        send(e, WM_LBUTTONUP, 0, b);
    }

    #[test]
    fn the_format_bar_s_acrylic_follows_what_is_under_it_and_ignores_the_rest() {
        let e = acrylic_editor(pattern(1600, 2000), false);
        // How often it was made; its picture of the canvas is always what a new one would be.
        let made = |what: &str| {
            let s = e.state.borrow();
            let count = s.flyout_scenes.get();
            let new = s.flyout_sample(s.scene_area().unwrap()).unwrap();
            s.flyout_scenes.set(count);
            let kept = s.flyout_scene.as_ref().unwrap();
            assert_eq!(kept.area(), new.area(), "{what}");
            assert!(
                kept.target.read_back().unwrap().bgra == new.target.read_back().unwrap().bgra,
                "the glass shows an old picture after {what}"
            );
            count
        };
        let write = |text: &str| {
            for c in text.bytes() {
                send(&e, WM_CHAR, usize::from(c), Point { x: 1, y: 0 });
            }
        };
        click(&e, ControlId::AddText);
        let (area, picture) = {
            let s = e.state.borrow();
            (s.scene_area().unwrap(), outer_px(s.shown()))
        };
        let far = Point {
            x: (area.left + area.right) / 2,
            y: picture.bottom - 80,
        };
        assert!(far.y > area.bottom + 80, "{area:?} {picture:?}");
        click_at(&e, far);
        write("ab");
        let before = made("a caption far below");
        assert!(before > 0);
        write("cdef");
        assert_eq!(made("typing far below"), before);
        // Next to the bar, each letter shows in what the blur reads.
        let y = area.bottom - 12;
        click_at(&e, Point { y, ..far });
        click_at(&e, Point { y, ..far });
        write("ab");
        let near = made("a caption next to the bar");
        assert!(near > before);
        write("MM");
        assert!(made("typing next to the bar") > near);
        // The bar held open under the caption's menu when Windows' transparency goes off.
        let mut s = e.state.borrow_mut();
        let area = s.scene_area().unwrap();
        s.pinned_scene = s.flyout_sample(area);
        s.set_acrylic(false);
        assert!(s.pinned_scene.is_none() && s.flyout_scene.is_none());
    }

    /// Each panel's glass kept shows what a new one would, and a panel that shows has one.
    fn assert_glass_fresh(s: &State, what: &str) {
        let pinned = s.markup.pinned_format().and_then(|f| s.sample_area(f.rect));
        for (panel, area, kept) in [
            ("flyout", s.scene_area(), &s.flyout_scene),
            ("format bar", pinned, &s.pinned_scene),
            ("toast", s.toast_scene_area(), &s.toast_scene),
            ("picker", s.picker_scene_area(), &s.picker_scene),
        ] {
            let Some(area) = area else { continue };
            let kept = kept
                .as_ref()
                .unwrap_or_else(|| panic!("{what}: no glass for the {panel}"));
            assert_eq!(kept.area(), area, "{what}: the {panel}'s glass");
            let new = s.scene_under(area).unwrap().read_back().unwrap();
            assert!(
                kept.target.read_back().unwrap().bgra == new.bgra,
                "{what}: the {panel}'s glass shows an old picture"
            );
        }
    }

    /// Opens the caption tool and writes `text` in a new caption at `at`.
    fn write_at(e: &Editor, at: Point, text: &str) {
        click_at(e, at);
        for c in text.bytes() {
            send(e, WM_CHAR, usize::from(c), Point { x: 1, y: 0 });
        }
        assert!(e.state.borrow().markup.editing_label());
    }

    /// A caption under the format bar, its text selected; where it was clicked.
    fn selected_caption(e: &Editor) -> Point {
        click(e, ControlId::AddText);
        let bar = e.state.borrow().scene_area().unwrap();
        let near = Point {
            x: (bar.left + bar.right) / 2,
            y: bar.bottom - 12,
        };
        write_at(e, near, "hello");
        let mut s = e.state.borrow_mut();
        let _ = s.markup.label_key(0x41, true, false, false);
        s.schedule();
        near
    }

    #[test]
    fn the_glass_follows_the_accent() {
        let e = acrylic_editor(pattern(1600, 2000), false);
        selected_caption(&e);
        let mut s = e.state.borrow_mut();
        assert!(s.scene_area().is_some());
        assert_glass_fresh(&s, "text selected next to the bar");
        s.accent = [0, 0, 255, 255];
        s.whole = true;
        s.schedule();
        assert_glass_fresh(&s, "another accent colour");
    }

    #[test]
    fn the_toast_s_glass_follows_a_caption_s_frame_fading_out() {
        let e = acrylic_editor(pattern(800, 2000), true);
        let started = Instant::now();
        let at = |ms| {
            let mut s = e.state.borrow_mut();
            s.frame_clock = Some(started + Duration::from_millis(ms));
            s.paint_now().unwrap();
        };
        at(0);
        selected_caption(&e);
        for (ms, what) in [(50, "the frame fading in"), (1000, "the frame in")] {
            at(ms);
            assert_glass_fresh(&e.state.borrow(), what);
        }
        // The caption done as a message comes over it.
        {
            let mut s = e.state.borrow_mut();
            s.markup.finish_label(true);
            s.markup.close_flyout();
            s.show_toast(ToastKind::Note, "Copied to clipboard".into());
            s.schedule();
            assert!(s.markup.caption_frame().is_some());
        }
        for (ms, what) in [(1060, "the frame fading out"), (1500, "the frame gone")] {
            at(ms);
            assert_glass_fresh(&e.state.borrow(), what);
        }
        assert!(e.state.borrow().markup.caption_frame().is_none());
    }

    /// An editor with a caption's menu open, which holds the format bar open.
    fn caption_menu_editor() -> Editor {
        let e = acrylic_editor(pattern(1600, 2000), false);
        let near = selected_caption(&e);
        let inside = Point {
            x: near.x + 4,
            y: near.y + 8,
        };
        send(&e, WM_RBUTTONUP, 0, inside);
        assert!(e.state.borrow().markup.pinned_format().is_some());
        e
    }

    #[test]
    fn the_format_bar_held_open_keeps_its_glass_through_a_graphics_reset() {
        let e = caption_menu_editor();
        let mut s = e.state.borrow_mut();
        assert_glass_fresh(&s, "the menu open");
        s.lose_paints.0 = 1;
        s.whole = true;
        s.paint_logged(false);
        assert_eq!(s.lose_paints.0, 0);
        assert_glass_fresh(&s, "after a graphics reset");
    }

    #[test]
    fn a_menu_and_the_format_bar_it_holds_open_blur_once() {
        let e = caption_menu_editor();
        let mut s = e.state.borrow_mut();
        let mut paint = || {
            s.whole = true;
            s.paint_now().unwrap();
            s.backdrop.made() + s.pinned_backdrop.made()
        };
        let made = paint();
        for _ in 0..3 {
            assert_eq!(paint(), made, "blurred again with nothing changed");
        }
    }

    #[test]
    fn the_toast_s_acrylic_is_made_again_only_when_the_canvas_under_it_changes() {
        // A tall picture fills the canvas's height: the toast lies over its top.
        let e = acrylic_editor(pattern(800, 2000), false);
        let _ = e.state.borrow_mut().markup.choose_tool(Tool::Pen);
        e.state
            .borrow_mut()
            .show_toast(ToastKind::Note, "There was no text detected".into());
        e.state.borrow_mut().schedule();
        // What the toast's frames read is made once, with it (the blur with its shadow).
        let made = |e: &Editor| {
            let s = e.state.borrow();
            (s.toast_scenes, s.toast_backdrop.made())
        };
        assert_eq!(made(&e), (1, 1));
        let (area, picture) = {
            let s = e.state.borrow();
            // On a small screen it opens fitted to the width and runs on below the canvas.
            let picture = outer_px(s.shown()).intersect(&s.canvas()).unwrap();
            (s.toast_scene.as_ref().unwrap().area(), picture)
        };
        // Repaints elsewhere leave it: the pointer over the command row, a stroke far
        // below the toast.
        let highlighter = centre(e.control_rect(ControlId::Highlighter).unwrap());
        send(&e, WM_MOUSEMOVE, 0, highlighter);
        let far = Point {
            x: picture.left + 20,
            y: picture.bottom - 40,
        };
        assert!(far.y > area.bottom + 40, "{area:?} {picture:?}");
        stroke(
            &e,
            far,
            Point {
                x: far.x + 60,
                ..far
            },
        );
        assert_eq!(e.state.borrow().markup.doc.objects().count(), 1);
        assert_eq!(made(&e), (1, 1));
        // An edit under it: made again at each step that changed the canvas there (the
        // stroke's press, move and release), only then.
        let under = Point {
            x: (area.left + area.right) / 2,
            y: area.bottom - 20,
        };
        assert!(picture.contains(under), "{area:?} {picture:?}");
        stroke(
            &e,
            under,
            Point {
                x: under.x + 40,
                ..under
            },
        );
        assert_eq!(e.state.borrow().markup.doc.objects().count(), 2);
        assert_eq!(made(&e), (4, 4));
        send(&e, WM_MOUSEMOVE, 0, highlighter);
        assert_eq!(made(&e), (4, 4));
        // A zoom changes what lies under it.
        key(&e, EditorKey::ZoomIn);
        e.state.borrow_mut().schedule();
        assert_eq!(made(&e).0, 5);
        assert!(e.toast().is_some());
    }

    /// A zoom says how far the picture is zoomed in a chip over the canvas's bottom, which
    /// goes once its hold after the last step is over; opening the editor shows none.
    #[test]
    fn a_zoom_shows_its_percentage_in_a_chip_until_the_hold_ends() {
        let e = plain_editor(None, false);
        assert!(e.state.borrow().zoom_chip.is_none());
        let start = Instant::now();
        e.state.borrow_mut().frame_clock = Some(start);
        key(&e, EditorKey::ZoomIn);
        let (text, rect, canvas, factor, above) = {
            let s = e.state.borrow();
            let chip = s.zoom_chip.clone().expect("a chip after a zoom");
            let above = s.px(ZOOM_CHIP_ABOVE_DIP);
            (chip.text, chip.rect, s.canvas(), s.zoom.factor, above)
        };
        assert_eq!(text, format!("{}%", (factor * 100.0).round() as u32));
        let centre = (rect.left + rect.right) / 2;
        assert!((centre - (canvas.left + canvas.right) / 2).abs() <= 1);
        assert_eq!(rect.bottom, canvas.bottom - above);
        e.state.borrow_mut().frame_clock = Some(start + ZOOM_CHIP_HOLD / 2);
        key(&e, EditorKey::ZoomIn);
        let chip = || e.state.borrow().zoom_chip.as_ref().map(|t| t.text.clone());
        let newest = chip().expect("a chip after the next zoom");
        assert_ne!(text, newest);
        let tick = || send(&e, WM_TIMER, ZOOM_CHIP_TIMER, Point { x: 0, y: 0 });
        e.state.borrow_mut().frame_clock = Some(start + ZOOM_CHIP_HOLD);
        tick();
        assert_eq!(chip(), Some(newest));
        e.state.borrow_mut().frame_clock = Some(start + ZOOM_CHIP_HOLD + ZOOM_CHIP_HOLD / 2);
        tick();
        assert!(e.state.borrow().zoom_chip.is_none());
    }

    #[test]
    fn a_flyout_or_menu_opening_fades_the_toast_out_at_once() {
        let e = acrylic_editor(pattern(400, 300), true);
        e.state
            .borrow_mut()
            .show_toast(ToastKind::Done, "File saved".into());
        // In and held.
        toast_earlier(&e, Duration::from_millis(500));
        let rest = {
            let s = e.state.borrow();
            let t = s.toast_shown().unwrap();
            assert_eq!((t.offset, t.opacity), (0, 255));
            t.now()
        };
        click(&e, ControlId::More);
        assert!(e.flyout().is_some(), "the More menu opened");
        {
            let s = e.state.borrow();
            assert!(s.toast.as_ref().unwrap().dismissed.is_some());
            // Fading out where it is.
            let leaving = s.toast_shown().unwrap();
            assert_eq!(leaving.now(), rest);
        }
        // 167 ms on, it has gone, long before its hold of 1.5 s would end.
        toast_earlier(&e, Duration::from_millis(168));
        e.state.borrow_mut().toast_frame();
        assert_eq!(e.toast(), None);
        // A toast while the menu stays open is not dismissed.
        e.state
            .borrow_mut()
            .show_toast(ToastKind::Done, "Copied to clipboard".into());
        e.state.borrow_mut().schedule();
        assert!(e.state.borrow().toast.as_ref().unwrap().dismissed.is_none());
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

    #[test]
    fn picker_slip_keeps_the_copy_preference() {
        let e = picker_editor(false, PickerCopyFormat::Last);
        click(&e, ControlId::ColorPick);
        e.take_requests();
        let format = e.control_rect(ControlId::ColorFormat).unwrap();
        let toggle = e.control_rect(ControlId::CopyOnClick).unwrap();
        let y = centre(format).y;
        let a = Point {
            x: format.right - 1,
            y,
        };
        let b = Point {
            x: toggle.left + 1,
            y,
        };
        assert_eq!(picker_bar(&e).hit(a), Some(ControlId::ColorFormat));
        assert_eq!(picker_bar(&e).hit(b), Some(ControlId::CopyOnClick));
        send(&e, WM_LBUTTONDOWN, MK_LBUTTON, a);
        send(&e, WM_MOUSEMOVE, MK_LBUTTON, b);
        send(&e, WM_LBUTTONUP, 0, b);
        let requests = e.take_requests();
        assert!(requests.is_empty(), "{a:?} to {b:?} sent {requests:?}");
    }

    fn state_of(bar: &Bar, id: ControlId) -> Option<ControlState> {
        bar.controls.iter().find(|c| c.id == id).map(|c| c.state)
    }

    /// A key, as Windows sends it, with no key held ([`hold_keys_for_tests`]): the window
    /// reads Shift and Ctrl with [`key_down`], which under test never reads the real
    /// keyboard, so a key the user holds while the tests run cannot turn a Tab into
    /// Shift+Tab.
    fn press_key(e: &Editor, vk: u16) {
        hold_keys_for_tests(&[]);
        send(e, WM_KEYDOWN, usize::from(vk), Point { x: 0, y: 0 });
    }

    #[test]
    fn ime_editor_cancellation_restores_the_caption_selection_without_an_undo_step() {
        use windows::Win32::UI::WindowsAndMessaging::{
            WM_IME_ENDCOMPOSITION, WM_IME_STARTCOMPOSITION,
        };
        let e = held_auto_copying();
        click(&e, ControlId::AddText);
        write_at(&e, over(&e, 120.0, 100.0), "old");
        press_with(&e, VIRTUAL_KEY(0x41), &[VK_CONTROL], false, false);
        let mut s = e.state.borrow_mut();
        assert!(crate::ime::simulate_focus(s.hwnd, true));
        for _ in 0..2 {
            assert_eq!(
                s.handle(WM_IME_STARTCOMPOSITION, WPARAM(0), LPARAM(0)),
                Some(LRESULT(0))
            );
        }
        s.markup.compose("", "가", 1);
        assert_eq!(
            s.handle(WM_IME_ENDCOMPOSITION, WPARAM(0), LPARAM(0)),
            Some(LRESULT(0))
        );
        crate::ime::leave(s.hwnd);
        s.markup.label_char(b'X'.into());
        s.markup.label_key(0x5a, true, false, false);
        s.markup.finish_label(true);
        assert!(
            matches!(s.markup.doc.objects().next(), Some((_, snip_draw::Object::Text(t))) if t.text == "old")
        );
    }

    #[test]
    fn annotation_pin_shortcut_respects_the_current_setting() {
        let e = held_auto_copying();
        click(&e, ControlId::AddText);
        let p = over(&e, 120.0, 100.0);
        let pin = || press_with(&e, VIRTUAL_KEY(0x54), &[VK_CONTROL], false, false);
        for enabled in [false, true] {
            click_at(&e, p);
            send(&e, WM_CHAR, 65, Point { x: 1, y: 0 });
            e.set_pins(enabled);
            pin();
            if enabled {
                assert!(matches!(e.take_requests().as_slice(), [EditorRequest::Pin]));
                let s = e.state.borrow();
                assert!(!s.markup.editing_label());
                assert!(
                    matches!(s.markup.doc.objects().next(), Some((_, snip_draw::Object::Text(t))) if t.text == "A")
                );
            } else {
                assert!(e.take_requests().is_empty());
                assert!(e.state.borrow().markup.editing_label());
                send(&e, WM_CHAR, 66, Point { x: 1, y: 0 });
                press_key(&e, VK_ESCAPE.0);
                let s = e.state.borrow();
                assert!(!s.markup.editing_label() && !s.markup.doc.can_undo());
                assert!(!s.copy_due && s.copy_back.is_none() && pictures().is_empty());
            }
        }
    }

    #[test]
    fn annotation_cancel_during_undo_press_keeps_the_redaction() {
        let e = held_auto_copying();
        let mask = redaction(20.0);
        e.state
            .borrow_mut()
            .markup
            .doc
            .add(snip_draw::Object::Redaction(snip_draw::Redaction {
                rect: mask,
            }));
        click(&e, ControlId::AddText);
        click_at(&e, over(&e, 120.0, 100.0));
        send(&e, WM_CHAR, 65, Point { x: 1, y: 0 });
        let undo = centre(e.control_rect(ControlId::Undo).unwrap());
        send(&e, WM_LBUTTONDOWN, MK_LBUTTON, undo);
        press_key(&e, VK_ESCAPE.0);
        send(&e, WM_LBUTTONUP, 0, undo);
        assert_eq!(redactions(&e), [mask]);
        let s = e.state.borrow();
        assert!(!s.markup.editing_label());
        assert!(s.markup.doc.can_undo() && !s.markup.doc.can_redo());
        assert!(!s.copy_due && s.copy_back.is_none() && pictures().is_empty());
    }

    #[test]
    fn caption_cut_waits_for_success_and_drops_the_reply_on_close() {
        thread_local! {
            static REPLY: RefCell<Option<crate::win_input::TextAnswer>> = const { RefCell::new(None) };
        }
        for close in [false, true] {
            let e = editor_with_text(pattern(300, 200));
            e.state.borrow_mut().copy_text = |text, reply| {
                assert_eq!(text, "hello");
                REPLY.set(Some(reply));
            };
            click(&e, ControlId::AddText);
            write_at(&e, over(&e, 120.0, 100.0), "hello");
            for key in *b"AX" {
                press_with(&e, VIRTUAL_KEY(key.into()), &[VK_CONTROL], false, false);
            }
            let mut s = e.state.borrow_mut();
            assert!(s.markup.label_modified());
            let reply = REPLY.take().unwrap();
            if close {
                s.close_now();
                assert!(s.copying_text.is_none());
                reply(true);
                assert!(!s.answers.pending.load(Ordering::Acquire));
            } else {
                reply(true);
                s.read_answers(false);
                assert!(!s.markup.label_modified());
            }
        }
    }

    #[test]
    fn annotation_copy_supersedes_older_picture_work_only_on_success() {
        for readback in [false, true] {
            let e = held_auto_copying();
            let point = over(&e, 120.0, 100.0);
            {
                let mut s = e.state.borrow_mut();
                s.copy_text = |_, reply| reply(false);
                redact_step(&mut s, redaction(20.0));
            }
            click(&e, ControlId::AddText);
            click_at(&e, point);
            click(&e, ControlId::Undo);
            assert_eq!(redactions(&e), [redaction(20.0)]);
            assert!(e.state.borrow().markup.editing_label());
            send(&e, WM_CHAR, 65, Point { x: 1, y: 0 });
            click(&e, ControlId::Redo);
            assert!(e.state.borrow().markup.editing_label());
            let ctrl = |key| press_with(&e, VIRTUAL_KEY(key), &[VK_CONTROL], false, false);
            ctrl(0x41);
            ctrl(0x43);
            {
                let mut s = e.state.borrow_mut();
                assert!(s.copy_due, "failed copy must retain the held picture");
                if readback {
                    s.fire_held_copy(true);
                    assert!(s.copy_back.is_some());
                    // Not ready before the text is copied: it would rightly go out first.
                    s.hold_read_back = true;
                }
                s.copy_text = record_text;
                s.auto.note(Effect::Changed);
            }
            ctrl(if readback { 0x58 } else { 0x43 });
            assert_eq!(copied(), ["A"]);
            let mut s = e.state.borrow_mut();
            s.hold_read_back = false;
            s.fire_held_copy(true);
            s.poll_copy();
            assert!(!s.copy_due && s.copy_back.is_none() && pictures().is_empty());
            redact_step(&mut s, redaction(70.0));
            assert!(s.copy_due, "the next change must still copy");
        }
    }

    #[test]
    fn annotation_editor_accepts_unicode_reopens_and_undoes_one_edit_at_a_time() {
        let e = editor_with_text(Arc::new(Bitmap::new(Size { w: 500, h: 300 })));
        let point = over(&e, 80.0, 100.0);
        let type_text = |text: &str| {
            for unit in text.encode_utf16() {
                send(&e, WM_CHAR, usize::from(unit), Point { x: 1, y: 0 });
            }
        };
        let text = || match e.document().objects().next().unwrap().1 {
            snip_draw::Object::Text(t) => {
                assert_eq!(t.caret, None);
                t.text.clone()
            }
            _ => panic!("expected a text annotation"),
        };
        click(&e, ControlId::AddText);
        click_at(&e, point);
        type_text("Caff\u{e8} \u{1f642}!");
        press_key(&e, 0x25);
        press_key(&e, 0x08);
        type_text("\u{1f30d}");
        press_key(&e, 0x23); // End, past the exclamation mark.
        press_with(&e, VK_RETURN, &[VK_SHIFT], false, false);
        type_text("OK");
        assert_eq!(e.drawing(), (0, true));
        assert!(e.is_modified());
        press_key(&e, VK_RETURN.0);
        let original = "Caff\u{e8} \u{1f30d}!\nOK";
        assert_eq!(text(), original);
        let inside = over(&e, 90.0, 110.0);
        click_at(&e, inside);
        type_text(" discarded");
        press_key(&e, VK_ESCAPE.0);
        assert_eq!(text(), original);
        click_at(&e, inside);
        press_with(
            &e,
            windows::Win32::UI::Input::KeyboardAndMouse::VK_END,
            &[VK_CONTROL],
            false,
            false,
        );
        type_text("!");
        click(&e, ControlId::Select);
        assert_eq!(text(), format!("{original}!"));
        key(&e, EditorKey::Undo);
        assert_eq!(text(), original);
        key(&e, EditorKey::Undo);
        assert_eq!(e.drawing(), (0, false));
        key(&e, EditorKey::Redo);
        assert_eq!(text(), original);
    }

    #[test]
    fn choosing_the_colour_picker_shows_the_shared_bar_under_the_command_row() {
        use ControlId::*;
        let e = picker_editor(true, PickerCopyFormat::Last);
        click(&e, ColorPick);
        assert_eq!(e.tool(), Tool::ColorPicker);
        assert_eq!(e.flyout(), None, "no flyout: the bar");
        let bar = picker_bar(&e);
        assert_eq!(
            bar.controls.iter().map(|c| c.id).collect::<Vec<_>>(),
            [Back, HexValue, ColorFormat, CopyOnClick, Close]
        );
        // Nothing picked yet: the value cannot be copied; the toggle shows the setting.
        assert_eq!(state_of(&bar, HexValue), Some(ControlState::Disabled));
        assert_eq!(state_of(&bar, CopyOnClick), Some(ControlState::Checked));
        // Centred 8 DIPs under the command row, over the canvas.
        let (client, scale) = {
            let s = e.state.borrow();
            (s.client, s.scale)
        };
        let px = |dip: f32| dip_to_px(dip, scale);
        assert_eq!(bar.rect.top, px(COMMAND_ROW_DIP) + px(8.0));
        assert!(((bar.rect.left + bar.rect.right) / 2 - client.w as i32 / 2).abs() <= 1);
        // The magnifier at the pointer over the picture; before a pick the bar shows the
        // colour under it, live: its value cannot be clicked yet.
        send(&e, WM_MOUSEMOVE, 0, over(&e, 30.5, 250.5));
        assert_eq!(e.magnifier_centre(), Some(pattern_colour(30, 250)));
        let live = picker_bar(&e);
        assert_eq!(live.ink, vec![(HexValue, pattern_colour(30, 250))]);
        assert_eq!(state_of(&live, HexValue), Some(ControlState::Disabled));
        assert!(copied().is_empty());
        // The magnifier never shows over the bar.
        send(&e, WM_MOUSEMOVE, 0, centre(bar.rect));
        assert_eq!(e.magnifier_centre(), None);
        // The button again: it has no flyout, picking goes on.
        click(&e, ColorPick);
        assert_eq!(e.flyout(), None);
        assert_eq!(e.tool(), Tool::ColorPicker);
        assert!(e.picker_bar().is_some());
    }

    /// The overlay and the editor build the picker's bar with the same code: the editor's is
    /// [`snip_render::color_picker_bar`], the overlay's, moved under its command row.
    #[test]
    fn the_editor_s_picker_bar_is_the_overlay_s_bar() {
        let e = picker_editor(false, PickerCopyFormat::Last);
        click(&e, ControlId::ColorPick);
        click_at(&e, over(&e, 30.5, 250.5));
        let bar = picker_bar(&e);
        let (client, scale) = {
            let s = e.state.borrow();
            (s.client, s.scale)
        };
        let monitor = Monitor {
            id: MonitorId(0),
            bounds: Rect {
                left: 0,
                top: 0,
                right: client.w as i32,
                bottom: client.h as i32,
            },
            scale_percent: scale,
            hdr: false,
        };
        let overlay = snip_render::color_picker_bar(
            &monitor,
            pattern_colour(30, 250),
            ColorFormat::Hex,
            false,
        );
        let (dx, dy) = (
            bar.rect.left - overlay.rect.left,
            bar.rect.top - overlay.rect.top,
        );
        let moved = overlay.with_states_of(&bar).translate(dx, dy);
        assert_eq!(bar, moved);
    }

    /// The copy button showing the check on the picker's bar, as the window shows it now.
    fn checked(e: &Editor) -> Option<ControlId> {
        e.state.borrow_mut().schedule();
        let marked: Vec<ControlId> = picker_bar(e)
            .controls
            .iter()
            .filter(|c| c.copied)
            .map(|c| c.id)
            .collect();
        assert!(marked.len() <= 1, "{marked:?}");
        marked.first().copied()
    }

    /// The check's clock moved on by `ms`, as if that much time had passed.
    fn check_later(e: &Editor, ms: u64) {
        e.state
            .borrow_mut()
            .copied
            .age_by(Duration::from_millis(ms));
    }

    #[test]
    fn a_pick_copies_its_value_and_the_bar_confirms_it_with_the_check() {
        use ControlId::{ColorPick, FormatRgb, HexValue, RgbValue};
        let e = picker_editor(true, PickerCopyFormat::Last);
        click(&e, ColorPick);
        let at = over(&e, 30.5, 250.5);
        click_at(&e, at);
        let first = pattern_colour(30, 250);
        let hex = ColorFormat::Hex.text(first);
        assert_eq!(
            copied(),
            vec![hex.clone()],
            "HEX until one is copied by hand"
        );
        let bar = picker_bar(&e);
        assert_eq!(bar.ink, vec![(HexValue, first)]);
        assert_eq!(state_of(&bar, HexValue), Some(ControlState::Normal));
        assert_eq!(e.flyout(), None);
        // The bar shows what was copied: its value's copy button shows the check,
        // not a toast.
        assert_eq!(checked(&e), Some(HexValue));
        assert_eq!(e.toast(), None);
        // The bar's value copies it again.
        click(&e, HexValue);
        assert_eq!(copied(), vec![hex]);
        assert_eq!(checked(&e), Some(HexValue));
        // RGB from the format menu: the value shown is no longer what was copied.
        click(&e, ControlId::ColorFormat);
        assert!(picker_bar(&e).menu_open());
        click(&e, FormatRgb);
        let bar = picker_bar(&e);
        assert!(!bar.menu_open());
        assert_eq!(state_of(&bar, RgbValue), Some(ControlState::Normal));
        assert_eq!(e.state.borrow().picker_format, ColorFormat::Rgb);
        assert_eq!(checked(&e), None);
        // RGB copied by hand: the next pick copies RGB, and its check shows.
        click(&e, RgbValue);
        assert_eq!(copied(), vec![ColorFormat::Rgb.text(first)]);
        assert_eq!(checked(&e), Some(RgbValue));
        let second = pattern_colour(60, 270);
        click_at(&e, over(&e, 60.5, 270.5));
        assert_eq!(copied(), vec![ColorFormat::Rgb.text(second)]);
        assert_eq!(picker_bar(&e).ink, vec![(RgbValue, second)]);
        assert_eq!(checked(&e), Some(RgbValue));
        assert_eq!(e.toast(), None);
        // With the menu open, a click on the picture only closes it.
        click(&e, ControlId::ColorFormat);
        click_at(&e, over(&e, 40.5, 260.5));
        assert!(!picker_bar(&e).menu_open());
        assert!(copied().is_empty());
        assert_eq!(picker_bar(&e).ink, vec![(RgbValue, second)]);
    }

    /// The check shows for 1.5 s, a new copy starting it again, then goes back to Copy's
    /// glyph; leaving the picker ends it at once. Its tooltip says "Copied" meanwhile.
    #[test]
    fn the_picker_s_check_lasts_1_5_s_and_ends_when_picking_does() {
        use ControlId::{Back, ColorPick, HexValue};
        let e = picker_editor(true, PickerCopyFormat::Hex);
        click(&e, ColorPick);
        click_at(&e, over(&e, 30.5, 250.5));
        assert_eq!(checked(&e), Some(HexValue));
        let tip = {
            let s = e.state.borrow();
            let k = s.picker.as_ref().unwrap();
            let bounds = Rect {
                left: 0,
                top: 0,
                right: s.client.w as i32,
                bottom: s.client.h as i32,
            };
            tooltip_for(&k.bar, HexValue, bounds).unwrap().text
        };
        assert_eq!(tip, snip_render::COPIED_TIP);
        check_later(&e, 1000);
        click(&e, HexValue);
        check_later(&e, 1000);
        assert_eq!(
            checked(&e),
            Some(HexValue),
            "started again by the second copy"
        );
        check_later(&e, 500);
        assert_eq!(checked(&e), None, "1.5 s after the last copy");
        // Copied again, then Back: gone at once, and not there when picking again.
        click(&e, HexValue);
        assert_eq!(checked(&e), Some(HexValue));
        click(&e, Back);
        assert!(e.picker_bar().is_none());
        assert_eq!(e.state.borrow().copied.id(), None);
        click(&e, ColorPick);
        assert_eq!(checked(&e), None);
        copied();
    }

    /// The check cross-fades with Copy's glyph; with Windows' "Animation effects" off the
    /// glyphs swap at once.
    #[test]
    fn the_picker_s_check_fades_in_only_with_animation_effects_on() {
        for animations in [true, false] {
            let e = acrylic_editor(pattern(400, 300), animations);
            e.state.borrow_mut().copy_text = record_text;
            e.set_picker_options(true, PickerCopyFormat::Hex);
            click(&e, ControlId::ColorPick);
            // The fade is read as of before the click, so a slow PC can't outlast it.
            let now = Instant::now();
            click_at(&e, over(&e, 30.5, 250.5));
            e.state.borrow_mut().schedule();
            let fading = {
                let mut s = e.state.borrow_mut();
                let k = s.picker.as_mut().unwrap();
                k.motion.update(&k.bar, None, now);
                k.motion.motion(now).copy_fades
            };
            assert_eq!(!fading.is_empty(), animations, "{fading:?}");
            copied();
        }
    }

    /// "Copy on click" is one setting for every window: the editor's toggle asks Core to
    /// remember it (Core then tells the other editors), and a change from elsewhere (the
    /// overlay's toggle, the settings) shows on the bar.
    #[test]
    fn the_copy_on_click_toggle_is_the_overlay_s_setting() {
        let e = picker_editor(true, PickerCopyFormat::Last);
        click(&e, ControlId::ColorPick);
        e.take_requests();
        click(&e, ControlId::CopyOnClick);
        assert_eq!(
            e.take_requests(),
            vec![EditorRequest::PickerCopyOnClick(false)]
        );
        assert_ne!(
            state_of(&picker_bar(&e), ControlId::CopyOnClick),
            Some(ControlState::Checked)
        );
        // Off: a pick only shows.
        click_at(&e, over(&e, 30.5, 250.5));
        assert!(copied().is_empty());
        assert_eq!(e.toast(), None);
        // Turned on elsewhere, in RGB.
        e.set_picker_options(true, PickerCopyFormat::Rgb);
        assert_eq!(
            state_of(&picker_bar(&e), ControlId::CopyOnClick),
            Some(ControlState::Checked)
        );
        click_at(&e, over(&e, 30.5, 250.5));
        assert_eq!(
            copied(),
            vec![ColorFormat::Rgb.text(pattern_colour(30, 250))]
        );
    }

    /// The overlay's meanings, as an editor allows: Back and Esc return to the tool chosen
    /// before the picker, Close leaves picking for Select; Esc first closes the open menu.
    #[test]
    fn back_esc_and_close_leave_the_picker() {
        let e = picker_editor(false, PickerCopyFormat::Last);
        let gone = |e: &Editor| {
            assert!(e.picker_bar().is_none());
            assert_eq!(e.magnifier_centre(), None);
        };
        click(&e, ControlId::Pen);
        click(&e, ControlId::ColorPick);
        send(&e, WM_MOUSEMOVE, 0, over(&e, 30.5, 250.5));
        assert!(e.magnifier_centre().is_some());
        click(&e, ControlId::Back);
        assert_eq!(e.tool(), Tool::Pen);
        gone(&e);
        click(&e, ControlId::ColorPick);
        click(&e, ControlId::ColorFormat);
        press_key(&e, VK_ESCAPE.0);
        assert!(!picker_bar(&e).menu_open(), "Esc closes the menu first");
        assert_eq!(e.tool(), Tool::ColorPicker);
        press_key(&e, VK_ESCAPE.0);
        assert_eq!(e.tool(), Tool::Pen);
        gone(&e);
        click(&e, ControlId::ColorPick);
        click(&e, ControlId::Close);
        assert_eq!(e.tool(), Tool::Select);
        gone(&e);
        // Another tool chosen: the bar goes with the picker.
        click(&e, ControlId::ColorPick);
        click(&e, ControlId::Highlighter);
        assert_eq!(e.tool(), Tool::Highlighter);
        gone(&e);
    }

    /// The bar's keyboard is the overlay's ([`bar_key`]): Tab moves the focus, Enter or
    /// Alt+Down opens the focused drop-down, the arrows and Enter choose in its menu, Enter
    /// with nothing focused picks under the pointer.
    #[test]
    fn the_picker_s_bar_answers_the_overlay_s_keys() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_TAB};
        let e = picker_editor(false, PickerCopyFormat::Last);
        click(&e, ControlId::ColorPick);
        click_at(&e, over(&e, 30.5, 250.5));
        // Back, the value, then the format drop-down.
        for _ in 0..3 {
            press_key(&e, VK_TAB.0);
        }
        let focus = |e: &Editor| e.state.borrow().picker.as_ref().and_then(|k| k.focus);
        assert_eq!(focus(&e), Some(ControlId::ColorFormat));
        press_key(&e, VK_RETURN.0);
        assert!(picker_bar(&e).menu_open());
        press_key(&e, VK_DOWN.0);
        press_key(&e, VK_RETURN.0);
        assert!(!picker_bar(&e).menu_open());
        assert_eq!(e.state.borrow().picker_format, ColorFormat::Rgb);
        // Alt+Down opens it too, as a system key.
        send(
            &e,
            WM_SYSKEYDOWN,
            usize::from(VK_DOWN.0),
            Point { x: 0, y: 0 },
        );
        assert!(picker_bar(&e).menu_open());
        press_key(&e, VK_ESCAPE.0);
        assert!(!picker_bar(&e).menu_open());
        assert_eq!(e.tool(), Tool::ColorPicker);
    }

    /// Every flyout of the command row opens under its button inside the window, even in
    /// the lowest and narrowest window the editor lets itself be made; the colour picker's
    /// bar fits under the row there, with its menu under it.
    #[test]
    fn the_smallest_editor_window_holds_each_flyout_under_its_button() {
        let e = editor_with_text(pattern(400, 300));
        let hwnd = e.state.borrow().hwnd;
        // Far smaller than it allows: it stops at its least size.
        // SAFETY: our own window, on its thread.
        unsafe {
            SetWindowPos(hwnd, None, 0, 0, 200, 150, SWP_NOZORDER | SWP_NOACTIVATE).unwrap();
        }
        let (client, scale, row) = {
            let s = e.state.borrow();
            let bar = s.markup.shown_toolbar().unwrap().clone();
            (s.client, s.scale, bar)
        };
        let px = |dip: f32| dip_to_px(dip, scale);
        assert_eq!(client.w as i32, command_row_min_width(&row));
        assert_eq!(client.h as i32, command_row_min_height(&row));
        let inner = Rect {
            left: px(8.0),
            top: 0,
            right: client.w as i32 - px(8.0),
            bottom: client.h as i32 - px(8.0),
        };
        for id in [
            ControlId::Pen,
            ControlId::Highlighter,
            ControlId::Eraser,
            ControlId::Shapes,
            ControlId::Blur,
            ControlId::Zoom,
            ControlId::More,
        ] {
            // Chosen, then its flyout (a command's opens at once).
            click(&e, id);
            if e.flyout().is_none() {
                click(&e, id);
            }
            let s = e.state.borrow();
            let f = s.markup.flyout.as_ref().unwrap_or_else(|| panic!("{id:?}"));
            let button = s
                .markup
                .shown_toolbar()
                .and_then(|b| b.controls.iter().find(|c| c.id == id))
                .unwrap()
                .rect;
            let r = f.rect;
            assert!(
                r.left >= inner.left
                    && r.right <= inner.right
                    && r.bottom <= inner.bottom
                    && r.top == button.bottom + px(4.0),
                "{id:?}: {r:?} in {client:?}, button {button:?}"
            );
            drop(s);
            key(&e, EditorKey::Escape);
            key(&e, EditorKey::Escape);
        }
        let fits =
            |r: Rect| r.left >= inner.left && r.right <= inner.right && r.bottom <= inner.bottom;
        click(&e, ControlId::ColorPick);
        let bar = picker_bar(&e);
        assert!(fits(bar.rect), "{:?} in {client:?}", bar.rect);
        assert_eq!(bar.rect.top, px(COMMAND_ROW_DIP) + px(8.0));
        click(&e, ControlId::ColorFormat);
        let menu = picker_bar(&e).menu.rect;
        assert!(fits(menu), "{menu:?} in {client:?}");
        key(&e, EditorKey::Escape);
    }

    /// A move to a monitor of another DPI: the window takes the suggested rectangle with
    /// its state free, so it records its new size and keeps the least size of the new
    /// scale, even when the rectangle suggested is smaller.
    #[test]
    fn a_dpi_change_records_the_new_size_and_keeps_the_new_least_size() {
        let e = editor_with_text(pattern(400, 300));
        let hwnd = e.state.borrow().hwnd;
        // SAFETY: a plain query on our window.
        let now = unsafe { GetDpiForWindow(hwnd) };
        // A larger scale: the frame keeps the present one's size here, and at a smaller scale
        // that would take a few pixels of the least size.
        let dpi = now + 48;
        // Far smaller than the least size.
        let mut suggested = RECT {
            left: 0,
            top: 0,
            right: 200,
            bottom: 150,
        };
        // SAFETY: our own window, on its thread; `suggested` lives through the call.
        unsafe {
            SendMessageW(
                hwnd,
                WM_DPICHANGED,
                Some(WPARAM((dpi | (dpi << 16)) as usize)),
                Some(LPARAM(std::ptr::from_mut(&mut suggested) as isize)),
            );
        }
        let s = e.state.borrow();
        assert_eq!(s.scale, dpi * 100 / 96);
        assert_eq!(
            s.client,
            frame_client_size(hwnd.0 as isize),
            "the size the window has"
        );
        let row = s.markup.shown_toolbar().unwrap();
        assert_eq!(row.scale_percent, s.scale);
        assert!(
            s.client.w as i32 >= command_row_min_width(row),
            "{:?}",
            s.client
        );
        assert!(
            s.client.h as i32 >= command_row_min_height(row),
            "{:?}",
            s.client
        );
    }

    /// A new scale whose suggested place cannot be used: the window is laid out at that
    /// scale where it is, at the size it has.
    #[test]
    fn a_dpi_change_without_a_usable_place_still_changes_the_scale() {
        let e = editor_with_text(pattern(400, 300));
        let hwnd = e.state.borrow().hwnd;
        let place = || {
            let mut r = RECT::default();
            // SAFETY: a plain query on our window; `r` is a live local.
            unsafe { GetWindowRect(hwnd, &mut r) }.unwrap();
            r
        };
        let before = place();
        // SAFETY: a plain query on our window.
        let now = unsafe { GetDpiForWindow(hwnd) };
        let dpi = if now == 192 { 144 } else { 192 };
        let nowhere = RECT {
            left: -1_000_000,
            top: -1_000_000,
            right: -999_000,
            bottom: -999_000,
        };
        // SAFETY: our own window, on its thread; `nowhere` lives through the call.
        unsafe {
            SendMessageW(
                hwnd,
                WM_DPICHANGED,
                Some(WPARAM((dpi | (dpi << 16)) as usize)),
                Some(LPARAM(std::ptr::from_ref(&nowhere) as isize)),
            );
        }
        assert_eq!(place(), before);
        let s = e.state.borrow();
        assert_eq!(s.scale, dpi * 100 / 96);
        let row = s.markup.shown_toolbar().unwrap();
        assert_eq!(row.scale_percent, s.scale);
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

    /// Covering a code with a pen or a black box fades just its chip, even
    /// while a second code keeps the row visible.
    #[test]
    fn covered_chips_fade_independently_in_the_editor() {
        for on in [true, false] {
            let e = animated_editor_with_text(on);
            e.set_pen_hides(false);
            e.state.borrow_mut().markup.doc.add(line_over_mail());
            let (job, reply) = scan(&e);
            let t = Instant::now();
            e.state.borrow_mut().frame_clock = Some(t);
            answer(
                &job,
                reply,
                mail_words(),
                vec![
                    QrHit {
                        text: "one".into(),
                        rect: rect(75, 12, 91, 28),
                    },
                    QrHit {
                        text: "two".into(),
                        rect: rect(345, 12, 361, 28),
                    },
                ],
            );
            let step = |at| e.state.borrow_mut().frame_clock = Some(at);
            let frame = |at, count| {
                let mut s = e.state.borrow_mut();
                s.paint_now().unwrap();
                assert_eq!(s.shown_chips().len(), count);
                assert_eq!(s.chips_motion.running(at + snip_render::CLOSE / 2), on);
                assert!(!s.chips_motion.running(at + snip_render::CLOSE));
                if count == 1 {
                    assert_eq!(s.shown_chips()[0].copy.id, ControlId::QrCopy(1));
                    assert_eq!(
                        s.chips_motion.ghosts(at).next().map(|(c, _)| c.copy.id),
                        on.then_some(ControlId::QrCopy(0))
                    );
                }
            };
            frame(t, 2);
            let mut at = t;
            for hide in [true, false] {
                at += snip_render::CLOSE;
                step(at);
                e.set_pen_hides(hide);
                frame(at, if hide { 1 } else { 2 });
            }
            for (id, count) in [
                (ControlId::QuickRedact, 1),
                (ControlId::Undo, 2),
                (ControlId::Redo, 1),
            ] {
                at += snip_render::CLOSE;
                step(at);
                click(&e, id);
                frame(at, count);
            }
        }
    }

    /// Scan text's highlights and QR chips fade in when the scan is done and out when
    /// Scan text turns off, as tooltips do, their frames repainting round them
    /// only; at once with Windows' "Animation effects" off.
    #[test]
    fn scan_text_s_highlights_and_chips_fade_in_and_out_round_themselves() {
        use std::time::Instant;
        for on in [true, false] {
            let e = animated_editor_with_text(on);
            let (job, reply) = scan(&e);
            let code = QrHit {
                text: "https://example.com".to_owned(),
                rect: rect(500, 100, 600, 200),
            };
            // Every frame is worked out at the moment the fade starts: a loaded machine can
            // otherwise pass the whole fade before `paint_now` reads the clock.
            let answered = Instant::now();
            e.state.borrow_mut().frame_clock = Some(answered);
            answer(&job, reply, hello_world(), vec![code]);
            assert_eq!(e.toast(), Some(as_toast(DRAG_TO_SELECT)));
            let mut s = e.state.borrow_mut();
            s.paint_now().unwrap();
            assert_eq!(s.words_motion.live(answered).is_some(), on);
            assert_eq!(
                s.chips_motion.live(&s.scan.chips[0], answered).is_some(),
                on
            );
            // The next frames repaint round the words and the chip, not the canvas.
            let canvas = s.canvas();
            let area = |r: &Rect| u64::from(r.width()) * u64::from(r.height());
            assert_eq!(s.deferred, on);
            assert_eq!(!s.parts.is_empty(), on, "{:?}", s.parts);
            for r in &s.parts {
                assert!(area(r) * 4 < area(&canvas), "{r:?} of {canvas:?}");
            }
            drop(s);
            let turned_off = Instant::now();
            e.state.borrow_mut().frame_clock = Some(turned_off);
            click(&e, ControlId::ScanText);
            let mut s = e.state.borrow_mut();
            assert!(!s.markup.scan_text_on());
            s.paint_now().unwrap();
            let now = Instant::now();
            assert_eq!(s.words_motion.ghost(turned_off).is_some(), on);
            assert_eq!(s.chips_motion.ghosts(turned_off).next().is_some(), on);
            assert!(!s.words_motion.running(now + snip_render::CLOSE));
            assert!(!s.chips_motion.running(now + snip_render::CLOSE));
        }
    }

    /// A fading chip's layer is no larger than the chip paints ([`chip_layer`]), and shows
    /// the very pixels a layer as large as the canvas did: panel, buttons and the whole
    /// shadow, at every scale, in both themes, also at an odd place.
    #[test]
    fn a_fading_chip_paints_as_through_a_canvas_sized_layer() {
        let e = animated_editor_with_text(false);
        let s = e.state.borrow();
        let size = Size { w: 640, h: 360 };
        let bounds = rect(0, 0, 640, 360);
        let painted = |c: &Chip, dark: bool, layer: Option<RectF>, opacity: f32| {
            let mut target = s.renderer.offscreen(size).unwrap();
            let mut p = target.begin().unwrap();
            // Not one colour behind it: the blend of each pixel counts.
            p.fill_rect(RectF::from(bounds), [0x30, 0x90, 0xd0, 0xff]);
            p.fill_rect(RectF::from(rect(0, 0, 320, 360)), [0xf0, 0xf0, 0xf0, 0xff]);
            let hovered = Some(c.copy.id);
            let chip = |p: &mut Painter<'_>| {
                paint_chip_with(p, c, hovered, dark, s.accent, &s.backdrop, None, &[]);
            };
            match layer {
                Some(layer) => p.opacity_within(layer, opacity, chip),
                None => p.opacity(opacity, chip),
            }
            p.finish().unwrap();
            target.read_back().unwrap()
        };
        let mut shadow_seen = false;
        for scale in [100, 125, 150, 175, 250] {
            for (code, kind) in [
                (rect(280, 60, 360, 140), snip_text::QrKind::Link),
                (rect(301, 173, 344, 216), snip_text::QrKind::Text),
            ] {
                let label = "https://example.com/menu".to_owned();
                let c = snip_render::qr_chip(code, bounds, scale, label, kind, 0);
                let reach = dip_to_px(SHADOW_REACH_DIP, scale);
                for dark in [true, false] {
                    for opacity in [0.3, 0.75] {
                        let whole = painted(&c, dark, None, opacity);
                        let within = painted(&c, dark, Some(chip_layer(&c, reach)), opacity);
                        assert!(
                            within == whole,
                            "scale {scale}, {kind:?}, dark {dark}, opacity {opacity}"
                        );
                        // The shadow does paint past the panel: a layer of the panel
                        // alone would lose it.
                        shadow_seen |= painted(&c, dark, Some(chip_layer(&c, 0)), opacity) != whole;
                    }
                }
            }
        }
        assert!(shadow_seen, "the chip's shadow never showed past its panel");
    }

    /// The pointer on the colour picker's button makes what its bar's first frame needs
    /// ahead (its acrylic's picture, backdrops, shadows), so that frame only paints; a
    /// click without it makes them on the way, as before.
    #[test]
    fn the_picker_s_bar_is_made_ahead_when_its_button_is_hovered() {
        for hover in [true, false] {
            let e = animated_editor_with_text(true);
            e.state.borrow_mut().paint_now().unwrap();
            let button = centre(e.control_rect(ControlId::ColorPick).unwrap());
            if hover {
                send(&e, WM_MOUSEMOVE, 0, button);
                let s = e.state.borrow();
                assert!(s.picker_ready.is_some());
                assert!(s.picker_scene.is_some(), "its acrylic's picture");
            }
            click_at(&e, button);
            let s = e.state.borrow();
            assert!(s.picker.is_some());
            let first = s.picker_first_frame.map(|(_, ready)| ready);
            assert_eq!(first, Some(hover));
            assert!(s.picker_ready.is_none());
        }
    }

    /// A command row button blends into its hover over 83 ms: the row is painted again at
    /// the next frames until it has; with Windows' "Animation effects" off, nothing runs.
    #[test]
    fn a_command_row_button_blends_into_its_hover() {
        for on in [true, false] {
            let e = animated_editor_with_text(on);
            // The frames' clock stands still: however long a paint takes (a loaded or locked
            // PC once made one outlast the 83 ms), the blend begins at this time.
            let now = Instant::now();
            e.state.borrow_mut().frame_clock = Some(now);
            e.state.borrow_mut().paint_now().unwrap();
            let button = centre(e.control_rect(ControlId::ColorPick).unwrap());
            send(&e, WM_MOUSEMOVE, 0, button);
            let mut s = e.state.borrow_mut();
            s.paint_now().unwrap();
            let row = s.markup.shown_toolbar().unwrap().rect;
            assert_eq!(s.row_looks.running(now), on);
            assert_eq!(s.parts.contains(&row), on, "{:?}", s.parts);
            assert!(!s.row_looks.running(now + snip_render::BUTTON_BLEND));
        }
    }

    /// The picture point under window point `at` with the zoom and pan `view`.
    fn picture_under(view: (Zoom, PointF), at: PointF) -> PointF {
        let (z, pan) = view;
        PointF {
            x: (at.x - pan.x) / z.factor,
            y: (at.y - pan.y) / z.factor,
        }
    }

    /// The zoom buttons' keys and Fit glide over 167 ms about the point they zoom about,
    /// input already where they land; the wheel's zoom is at once; nothing glides with
    /// Windows' "Animation effects" off.
    #[test]
    fn a_zoom_from_the_buttons_glides_about_its_anchor_and_lands() {
        let e = animated_editor_with_text(true);
        let mut s = e.state.borrow_mut();
        let centre = s.canvas_centre();
        let start = (s.zoom, s.pan);
        s.key(EditorKey::ZoomIn);
        let g = s.zoom_glide.unwrap();
        let landed = (s.zoom, s.pan);
        assert!(landed.0.factor > start.0.factor);
        let mid = s.shown_view_at(g.since + Duration::from_millis(40));
        assert!(mid.0.factor > start.0.factor && mid.0.factor < landed.0.factor);
        let (a, b) = (picture_under(start, centre), picture_under(mid, centre));
        // Within a tenth of a picture pixel: the views in between are placed on whole device
        // pixels, so the point under the anchor may move by a fraction of one.
        assert!(
            (a.x - b.x).abs() < 0.1 && (a.y - b.y).abs() < 0.1,
            "{a:?} {b:?}"
        );
        assert_eq!(s.shown_view_at(g.since + ZOOM_GLIDE), landed);
        assert_eq!(s.zoom.factor, landed.0.factor, "input uses where it lands");
        // Fit from there: back to the fitted view, through views in between.
        s.key(EditorKey::Fit);
        let g = s.zoom_glide.unwrap();
        let mid = s.shown_view_at(g.since + Duration::from_millis(40));
        assert!(mid.0.factor < landed.0.factor && mid.0.factor > s.zoom.factor);
        assert_eq!(s.shown_view_at(g.since + ZOOM_GLIDE), (s.zoom, s.pan));
        // The wheel: at once.
        s.zoom_by(1, centre);
        assert!(s.zoom_glide.is_none());
        drop(s);
        let off = animated_editor_with_text(false);
        let mut s = off.state.borrow_mut();
        s.key(EditorKey::ZoomIn);
        assert!(s.zoom_glide.is_none());
    }

    /// A zoom glides on Windows 11's point-to-point curve, frame by frame at 60 and 240 Hz:
    /// under way on the first frame, never back, there at 167 ms.
    #[test]
    fn a_zoom_glides_on_the_point_to_point_curve() {
        let e = animated_editor_with_text(true);
        let mut s = e.state.borrow_mut();
        let from = s.zoom.factor;
        s.key(EditorKey::ZoomIn);
        let (since, to) = (s.zoom_glide.unwrap().since, s.zoom.factor);
        for hz in [60_u32, 240] {
            let mut last = from;
            for n in 1..=hz / 6 {
                let t = n as f32 / hz as f32;
                let f = s.shown_view_at(since + Duration::from_secs_f32(t)).0.factor;
                let e = snip_render::cubic_bezier(0.55, 0.55, 0.0, 1.0, (t / 0.167).min(1.0));
                let want = from * (to / from).powf(e);
                assert!(
                    (f - want).abs() < 1e-3 * want,
                    "{hz} Hz {n}: {f} for {want}"
                );
                assert!(f > last || f == to, "{hz} Hz {n}: {last} then {f}");
                last = f;
            }
        }
        assert_eq!(s.shown_view_at(since + ZOOM_GLIDE).0.factor, to);
    }

    /// Entering the crop tool on a cropped picture glides to the whole picture fitted: the
    /// glide starts with the kept part where it showed (its top-left on the same window
    /// point), though the pan now places the whole picture's; Apply glides back the same
    /// way.
    #[test]
    fn entering_and_applying_the_crop_glide_from_what_showed() {
        let e = animated_editor_with_text(true);
        let mut s = e.state.borrow_mut();
        let kept = Rect {
            left: 100,
            top: 60,
            right: 300,
            bottom: 200,
        };
        s.markup.doc.set_crop(Some(kept));
        s.fit();
        let before = (s.zoom, s.pan);
        s.start_crop();
        let g = s.zoom_glide.expect("it glides");
        let (z, pan) = s.shown_view_at(g.since);
        // The kept part's top-left, in the whole picture now shown.
        let corner = PointF {
            x: pan.x + kept.left as f32 * z.factor,
            y: pan.y + kept.top as f32 * z.factor,
        };
        assert_eq!(z.factor, before.0.factor);
        assert!((corner.x - before.1.x).abs() < 0.01 && (corner.y - before.1.y).abs() < 0.01);
        assert_eq!(s.shown_view_at(g.since + ZOOM_GLIDE), (s.zoom, s.pan));
        // Apply, once it has landed: from the whole picture back to the part, starting
        // where it showed.
        s.zoom_glide = None;
        let whole = (s.zoom, s.pan);
        s.end_crop(true);
        let g = s.zoom_glide.expect("it glides back");
        let (z, pan) = s.shown_view_at(g.since);
        assert_eq!(z.factor, whole.0.factor);
        let want = PointF {
            x: whole.1.x + kept.left as f32 * whole.0.factor,
            y: whole.1.y + kept.top as f32 * whole.0.factor,
        };
        assert!((pan.x - want.x).abs() < 0.01 && (pan.y - want.y).abs() < 0.01);
    }

    /// The crop's marks and the dim outside come in with the crop tool and go where its
    /// rectangle glides once it is applied; at once with "Animation effects" off.
    #[test]
    fn the_crop_s_marks_and_dim_come_in_and_go() {
        let later = Duration::from_secs(1);
        let e = animated_editor_with_text(true);
        let mut s = e.state.borrow_mut();
        let start = Instant::now();
        s.start_crop();
        let (on, look) = s.crop_painted(Some(start)).expect("the crop shows");
        assert_eq!(Some(on), s.crop_on_screen());
        let look = look.expect("it comes in");
        assert_eq!((look.dim, look.grow, look.marks), (0.0, 0.0, 0.0));
        assert_eq!(s.crop_painted(Some(start + later)), Some((on, None)));
        // In full by now.
        s.crop_motion = CropMotion::new(true);
        s.crop_motion.set(true, start.checked_sub(later).unwrap());
        let kept = rect(100, 60, 300, 200);
        s.crop = Some(kept);
        let end = Instant::now();
        s.end_crop(true);
        // It fades from where it was, on the rectangle kept wherever the view has it.
        let (at, look) = s.crop_painted(Some(end)).expect("it fades out");
        assert_eq!(at, round_px(s.on_screen(kept)));
        assert_eq!(look, Some(CropLook::IN));
        let faded = end + snip_render::MARKS_FADE + Duration::from_millis(40);
        let (_, look) = s.crop_painted(Some(faded)).unwrap();
        let look = look.unwrap();
        assert_eq!(look.marks, 0.0);
        assert!(look.dim > 0.0 && look.dim < 1.0);
        assert_eq!(s.crop_painted(Some(end + later)), None);
        // Settled (the acrylic's picture): never the one that went.
        assert_eq!(s.crop_painted(None), None);
        drop(s);

        let e = animated_editor_with_text(false);
        let mut s = e.state.borrow_mut();
        let start = Instant::now();
        s.start_crop();
        assert_eq!(s.crop_painted(Some(start)).map(|(_, l)| l), Some(None));
        s.end_crop(false);
        assert_eq!(s.crop_painted(Some(start)), None);
    }

    /// Opening Crop on a cropped picture brings the rest in step by step, not at the end,
    /// and with a Spotlight dimmed as it lands.
    #[test]
    fn the_rest_of_a_cropped_picture_fades_in_with_the_crop_tool() {
        for spot in [false, true] {
            let e = animated_editor_with_text(true);
            let mut s = e.state.borrow_mut();
            s.markup.doc.set_crop(Some(rect(400, 250, 800, 550)));
            if spot {
                s.markup.doc.set_spotlight(
                    snip_draw::spotlight::Spotlight {
                        dim: 60,
                        blur: 0,
                        lights: vec![snip_draw::spotlight::Light {
                            rect: rect(500, 300, 700, 500),
                            part: None,
                        }],
                    },
                    false,
                );
                s.spot_history(true);
            }
            s.fit();
            s.start_crop();
            s.zoom_glide = None;
            let mut away = |ms| {
                // Past Spotlight's own fade.
                let now = Instant::now() + Duration::from_secs(9);
                s.crop_motion = CropMotion::new(true);
                s.crop_motion.set(true, now - Duration::from_millis(ms));
                s.frame_clock = Some(now);
                s.whole = true;
                let mut target = s.target.take().unwrap();
                s.paint_into(&mut target, None).unwrap();
                let shot = target.read_back().unwrap();
                s.target = Some(target);
                let at = |x, y| {
                    let q = s.view().point(PointF { x, y });
                    shot.pixel(q.x as u32, q.y as u32).unwrap()
                };
                [at(150., 120.), at(1050., 690.)]
            };
            let shots = [0, 110].map(&mut away);
            let end = away(1000);
            let left = |shot: [[u8; 4]; 2]| -> i32 {
                let all = shot.as_flattened().iter().zip(end.as_flattened());
                all.map(|(a, b)| i32::from(a.abs_diff(*b))).sum()
            };
            let [first, late] = shots.map(left);
            assert!(first > 60, "spot {spot}: the canvas looks like the picture");
            // Bare canvas would come about halfway by the dim alone.
            assert!(late * 4 < first, "spot {spot}: {first} then {late}");
        }
    }

    #[test]
    fn a_failed_frame_drops_the_spotlight_tiles() {
        let e = animated_editor_with_text(false);
        let mut s = e.state.borrow_mut();
        s.markup.doc.set_spotlight(
            snip_draw::spotlight::Spotlight {
                dim: 60,
                blur: 40,
                lights: vec![snip_draw::spotlight::Light {
                    rect: rect(500, 300, 700, 500),
                    part: None,
                }],
            },
            false,
        );
        s.spot_history(true);
        // Past Spotlight's own fade.
        s.frame_clock = Some(Instant::now() + Duration::from_secs(9));
        for fails in [false, true, false] {
            s.fail_paint = fails;
            s.whole = true;
            s.paint_logged(false);
            assert!(!s.fail_paint);
            assert_eq!(s.picture_layer.get_mut().is_none(), fails);
        }
    }

    /// The crop tool's marks come in on the display's frames, each repainting round the
    /// marks only (the view stays and no dim shows round a crop of the whole picture),
    /// and once landed no more frames are asked for and they show in full.
    #[test]
    fn a_crop_motion_paints_round_its_marks_on_the_display_s_frames_until_it_lands() {
        let e = animated_editor_with_text(true);
        let mut s = e.state.borrow_mut();
        s.paint_now().unwrap();
        s.start_crop();
        s.paint_now().unwrap();
        assert!(s.crop_motion.running(Instant::now()));
        assert!(s.deferred, "its next frame waits for the display");
        let c = s.crop_on_screen().unwrap();
        let bands = crop_bands(c, c, crop_marks_reach(s.scale));
        assert!(bands.iter().all(|b| s.parts.contains(b)), "{:?}", s.parts);
        assert!(!s.parts.contains(&s.canvas()), "not the whole canvas");
        // Landed: the frame painted then shows the marks in full and asks for no other.
        s.crop_motion = CropMotion::new(true);
        s.crop_motion
            .set(true, Instant::now() - Duration::from_secs(1));
        s.paint_now().unwrap();
        assert!(bands.iter().all(|b| !s.parts.contains(b)), "{:?}", s.parts);
        assert_eq!(s.crop_painted(Some(Instant::now())), Some((c, None)));
    }

    /// A crop handle dragged on a shown window, its frames on the display's signal as on
    /// screen (one signal, taken by a frame's wait, back once a frame is presented). The
    /// press changes nothing, so its frame presents nothing and keeps the signal: each move
    /// after still paints, and what its frame repaints holds all that changed. Each
    /// frame's parts painted over the frame before (as the swap chain keeps the rest) give
    /// the canvas the whole window painted gives: marks and dim where the crop is, none
    /// where it was.
    #[test]
    fn each_move_of_a_crop_drag_shows_the_crop_where_it_is_and_clears_where_it_was() {
        // "Animation effects" off: the crop tool is in at once, so its frames are the drag's.
        let e = animated_editor_with_text(false);
        let (mut screen, corner, mine) = {
            let mut s = e.state.borrow_mut();
            s.start_crop();
            // Painted whole, and what it shows kept to compare the next frames with.
            s.schedule();
            assert!(!s.whole && s.last.is_some());
            let size = Size {
                w: s.client.w,
                h: s.client.h,
            };
            let mut screen = s.renderer.offscreen(size).unwrap();
            s.paint_into(&mut screen, None).unwrap();
            s.show = true;
            let c = s.crop_on_screen().unwrap();
            let mine = s.target.as_ref().and_then(Target::frame_waitable);
            (
                screen,
                Point {
                    x: c.right - 1,
                    y: c.bottom - 1,
                },
                mine,
            )
        };
        assert!(mine.is_some());
        let mut signal = true;
        // After a message: what it presented (`Some(None)`: the whole window), at once or
        // at the frame it asked for.
        let mut settle = |e: &Editor| {
            let taken = |e: &Editor| {
                let mut s = e.state.borrow_mut();
                match s.presented.replace(Vec::new()) {
                    Some(p) if p.is_empty() => None,
                    p => Some(p),
                }
            };
            let mut shown = taken(e);
            if e.state.borrow().deferred {
                assert!(signal, "a frame waits for a signal that never comes");
                signal = false;
                e.on_frame(mine);
                shown = taken(e).or(shown);
            }
            signal |= shown.is_some();
            shown
        };
        e.state.borrow_mut().presented = Some(Vec::new());
        send(&e, WM_LBUTTONDOWN, MK_LBUTTON, corner);
        assert!(
            e.state.borrow().crop_drag.is_some(),
            "the corner's handle held"
        );
        assert_eq!(settle(&e), None, "the press shows nothing new");
        let canvas = e.state.borrow().canvas();
        for k in 1..=5 {
            let before = e.state.borrow().crop_on_screen().unwrap();
            let to = Point {
                x: corner.x - 37 * k,
                y: corner.y - 23 * k,
            };
            send(&e, WM_MOUSEMOVE, MK_LBUTTON, to);
            let parts = settle(&e).unwrap_or_else(|| panic!("move {k}: nothing presented"));
            let s = e.state.borrow();
            let now = s.crop_on_screen().unwrap();
            assert_ne!(now, before, "move {k}: the crop follows the pointer");
            s.paint_into(&mut screen, parts.as_deref()).unwrap();
            let size = screen.size();
            let mut whole = s.renderer.offscreen(size).unwrap();
            s.paint_into(&mut whole, None).unwrap();
            let (got, want) = (screen.read_back().unwrap(), whole.read_back().unwrap());
            // The picture's high-quality scaling may differ by a step or two in a part;
            // marks or dim left behind differ by far more.
            let w = size.w as i32;
            let stale = (canvas.top..canvas.bottom)
                .flat_map(|y| (canvas.left..canvas.right).map(move |x| (x, y)))
                .find(|&(x, y)| {
                    let at = ((y * w + x) * 4) as usize;
                    let (a, b) = (&got.bgra[at..at + 4], &want.bgra[at..at + 4]);
                    a.iter().zip(b).any(|(a, b)| a.abs_diff(*b) > 8)
                });
            assert_eq!(
                stale, None,
                "move {k}, crop {before:?} -> {now:?}, parts {parts:?}"
            );
        }
        send(&e, WM_LBUTTONUP, 0, corner);
        e.state.borrow_mut().show = false;
    }

    #[test]
    fn crop_uses_the_release_position_even_without_a_move() {
        let e = animated_editor(false);
        click(&e, ControlId::Crop);
        let r = e.state.borrow().crop_on_screen().unwrap();
        let corner = Point {
            x: r.right,
            y: r.bottom,
        };
        send(&e, WM_LBUTTONDOWN, MK_LBUTTON, corner);
        send(
            &e,
            WM_LBUTTONUP,
            0,
            Point {
                x: corner.x - 16,
                y: corner.y - 20,
            },
        );
        key(&e, EditorKey::Enter);
        assert_eq!(e.crop(), Some(rect(0, 0, 384, 280)));
        key(&e, EditorKey::Undo);
        assert_eq!(e.crop(), None);
        key(&e, EditorKey::Redo);
        assert_eq!(e.crop(), Some(rect(0, 0, 384, 280)));
    }

    #[test]
    fn pan_uses_the_release_position_after_the_last_move() {
        let e = animated_editor_with_text(false);
        let a = over(&e, 600., 400.);
        e.state.borrow_mut().zoom_slider_to(MAX_ZOOM);
        let before = e.state.borrow().pan;
        send(&e, WM_MBUTTONDOWN, MK_MBUTTON, a);
        send(&e, WM_MOUSEMOVE, MK_MBUTTON, Point { x: a.x + 5, y: a.y });
        send(
            &e,
            WM_MBUTTONUP,
            0,
            Point {
                x: a.x + 17,
                y: a.y - 8,
            },
        );
        let after = e.state.borrow().pan;
        assert_eq!((after.x - before.x, after.y - before.y), (17., -8.));
    }

    #[test]
    fn sliders_use_the_release_position_even_without_a_move() {
        let e = animated_editor(false);
        click(&e, ControlId::Blur);
        send(&e, WM_LBUTTONDOWN, MK_LBUTTON, over(&e, 40., 50.));
        send(&e, WM_LBUTTONUP, 0, over(&e, 240., 150.));
        let initial = e.document();
        for id in [ControlId::Blur, ControlId::Zoom] {
            click(&e, id);
            let slider = e
                .state
                .borrow()
                .markup
                .flyout
                .as_ref()
                .unwrap()
                .slider
                .unwrap();
            let mut p = centre(slider.track);
            p.x = slider.track.left;
            send(&e, WM_LBUTTONDOWN, MK_LBUTTON, p);
            p.x = slider.track.right + 30;
            send(&e, WM_LBUTTONUP, 0, p);
            if id == ControlId::Blur {
                let mut s = e.state.borrow_mut();
                let Some(snip_draw::Object::Blur(b)) = s.markup.selected_object() else {
                    panic!()
                };
                assert_eq!(b.strength, 10);
                s.key(EditorKey::Undo);
                assert!(s.markup.doc.objects().eq(initial.objects()));
            } else {
                assert_eq!(e.zoom(), MAX_ZOOM);
            }
        }
    }

    /// A Ctrl+wheel while a zoom glides starts from the zoom shown then, not from where
    /// the glide would land, about the pointer; the glide ends there.
    #[test]
    fn a_wheel_mid_glide_starts_from_the_zoom_shown() {
        let e = animated_editor_with_text(true);
        let mut s = e.state.borrow_mut();
        let centre = s.canvas_centre();
        // Zoomed in far enough that the picture covers the canvas: nothing clamps.
        s.zoom_by(4, centre);
        s.key(EditorKey::ZoomIn);
        let g = s.zoom_glide.unwrap();
        let landed = (s.zoom, s.pan);
        let now = g.since + Duration::from_millis(40);
        let shown = s.shown_view_at(now);
        assert!(shown.0.factor < landed.0.factor);
        let at = Point {
            x: centre.x as i32 - 60,
            y: centre.y as i32 + 40,
        };
        let screen = s.to_screen(at);
        let lp = LPARAM((((screen.y as u16 as u32) << 16) | (screen.x as u16 as u32)) as isize);
        s.wheel(false, WPARAM((120 << 16) | 0x8), lp, now);
        let pointer = PointF {
            x: at.x as f32,
            y: at.y as f32,
        };
        let want = shown.0.step(1, pointer, shown.1);
        assert!(s.zoom_glide.is_none());
        assert!(
            (s.zoom.factor - want.0.factor).abs() < 1e-4,
            "{} {}",
            s.zoom.factor,
            want.0.factor
        );
        let (a, b) = (
            picture_under(shown, pointer),
            picture_under((s.zoom, s.pan), pointer),
        );
        assert!(
            (a.x - b.x).abs() < 0.01 && (a.y - b.y).abs() < 0.01,
            "{a:?} {b:?}"
        );
    }

    /// Provisional timing (a debug build, on a loaded machine) of the colour picker's bar's first frame in the editor at 150 %, with and
    /// without what it needs made ahead on hovering its button: the click's handling
    /// (scene, backdrops, first frame) and the first frame's paint and present alone. Run
    /// with `--run-ignored only --no-capture`; nothing is asserted.
    #[test]
    #[ignore = "timing only: prints numbers"]
    fn time_the_picker_s_first_frame() {
        let mut cold = (Vec::new(), Vec::new());
        let mut warm = (Vec::new(), Vec::new());
        let mut ahead = Vec::new();
        for round in 0..12 {
            let hover = round % 2 == 1;
            let e = animated_editor_with_text(true);
            e.state.borrow_mut().paint_now().unwrap();
            let button = centre(e.control_rect(ControlId::ColorPick).unwrap());
            send(&e, WM_MOUSEMOVE, 0, Point { x: 2, y: 300 });
            if hover {
                let hovered = std::time::Instant::now();
                send(&e, WM_MOUSEMOVE, 0, button);
                ahead.push(hovered.elapsed().as_secs_f64() * 1000.0);
            }
            let started = std::time::Instant::now();
            click_at(&e, button);
            let click = started.elapsed().as_secs_f64() * 1000.0;
            let (frame, ready) = e.state.borrow().picker_first_frame.unwrap();
            assert_eq!(ready, hover);
            let to = if hover { &mut warm } else { &mut cold };
            to.0.push(click);
            to.1.push(frame.as_secs_f64() * 1000.0);
        }
        let median = |v: &mut Vec<f64>| {
            v.sort_by(f64::total_cmp);
            v[v.len() / 2]
        };
        println!(
            "picker's bar made ahead on hovering its button: {:.2} ms",
            median(&mut ahead)
        );
        for (name, (c, f)) in [("not made ahead", &mut cold), ("made ahead", &mut warm)] {
            println!(
                "picker's first frame, {name}: click {:.2} ms (median of {}), paint and present {:.2} ms",
                median(c),
                c.len(),
                median(f),
            );
        }
    }

    fn animated_editor(on: bool) -> Editor {
        snip_win::set_dpi_awareness().unwrap();
        let e = Editor::open_with(
            pattern(400, 300),
            None,
            EditorOptions {
                show: false,
                auto_copy: false,
                text: true,
                animations: Some(on),
                ..EditorOptions::default()
            },
        )
        .unwrap();
        e.state.borrow_mut().copy_text = record_text;
        e
    }

    /// Every element that appears or disappears uses its category's motion: the
    /// picker's bar enters as a bar (fading in over 83 ms, sliding over 367 ms) on the
    /// display's frames and, once closed, is gone for input at once but fades out and
    /// slides up over 167 ms. With Windows' "Animation effects" off it comes and goes at
    /// once.
    #[test]
    fn the_picker_s_bar_enters_and_leaves_as_a_bar() {
        use ControlId::*;
        use std::time::{Duration, Instant};
        let e = animated_editor(true);
        let opened = Instant::now();
        let close = opened + Duration::from_millis(367);
        e.state.borrow_mut().frame_clock = Some(opened);
        click(&e, ColorPick);
        {
            let mut s = e.state.borrow_mut();
            s.paint_now().unwrap();
            let k = s.picker.as_ref().unwrap();
            let entering = k.motion.motion(opened).bar_entrance;
            assert!(entering.is_some_and(|e| e.slide < 1.0), "{entering:?}");
            assert_eq!(k.motion.motion(close).bar_entrance, None);
            assert!(s.deferred, "its next frame waits for the display");
        }
        e.state.borrow_mut().frame_clock = Some(close);
        click(&e, Back);
        {
            let s = e.state.borrow();
            assert!(s.picker.is_none(), "gone for input at once");
            let now = close;
            let leaving = s.picker_leaving.as_ref().expect("it fades out");
            assert!(leaving.bar_ghost(now).is_some());
            assert!(leaving.bar_ghost(now + snip_render::CLOSE).is_none());
            assert!(s.picker_scene.is_some() || !s.acrylic, "over its acrylic");
        }
        // "Animation effects" off meanwhile: it is gone at once, its acrylic with it.
        {
            let gone = animated_editor_with_text(true);
            gone.state.borrow_mut().frame_clock = Some(opened);
            click(&gone, ColorPick);
            gone.state.borrow_mut().paint_now().unwrap();
            gone.state.borrow_mut().frame_clock = Some(close);
            click(&gone, Back);
            let mut s = gone.state.borrow_mut();
            assert!(s.picker_leaving.is_some() && s.picker_scene.is_some());
            s.animations_changed(false);
            assert!(s.picker_leaving.is_none() && s.picker_scene.is_none());
        }
        // Opened again while it fades: it comes back from there, not from nothing.
        let reopened = close + snip_render::MOVING_FADE / 2;
        e.state.borrow_mut().frame_clock = Some(reopened);
        click(&e, ColorPick);
        {
            let mut s = e.state.borrow_mut();
            assert!(s.picker_leaving.is_none());
            s.paint_now().unwrap();
            let k = s.picker.as_ref().unwrap();
            // Resumed (one bar, no second ghost); where from is motion.rs's test.
            let m = k.motion.motion(reopened);
            assert!(m.bar_entrance.is_some() && m.bar_ghost.is_none(), "{m:?}");
        }
        let off = animated_editor(false);
        off.state.borrow_mut().frame_clock = Some(opened);
        click(&off, ColorPick);
        {
            let mut s = off.state.borrow_mut();
            s.paint_now().unwrap();
            let k = s.picker.as_ref().unwrap();
            assert_eq!(k.motion.motion(opened).bar_entrance, None);
        }
        click(&off, Back);
        assert!(off.state.borrow().picker_leaving.is_none(), "gone at once");
    }

    /// The picker's format drop-down unrolls from its top as the mode menu does and, once
    /// closed, fades out where it was, its frames painting no more than the bar and the
    /// menu; at once with Windows' "Animation effects" off.
    #[test]
    fn the_picker_s_format_menu_unrolls_and_fades_out_as_a_menu() {
        use ControlId::*;
        use std::time::Instant;
        for on in [true, false] {
            let e = animated_editor(on);
            // Even when painting finishes after the fade, the next frame
            // must cover all the menu pixels drawn by this one.
            let opening = Instant::now() - Duration::from_secs(3);
            let closing = opening + Duration::from_secs(1);
            e.state.borrow_mut().frame_clock = Some(opening);
            click(&e, ColorPick);
            click(&e, ColorFormat);
            let menu = {
                let mut s = e.state.borrow_mut();
                s.paint_now().unwrap();
                let k = s.picker.as_ref().unwrap();
                assert!(k.bar.menu_open());
                let reveal = k.motion.motion(opening).menu_reveal;
                assert_eq!(reveal.is_some(), on, "{reveal:?}");
                k.bar.menu.rect
            };
            e.state.borrow_mut().frame_clock = Some(closing);
            click(&e, ColorFormat);
            let mut s = e.state.borrow_mut();
            s.paint_now().unwrap();
            let now = closing + snip_render::MOVING_FADE / 2;
            s.frame_clock = Some(now);
            s.paint_now().unwrap();
            let k = s.picker.as_ref().unwrap();
            assert!(!k.bar.menu_open(), "closed for input at once");
            assert_eq!(k.motion.menu_closing(now), on);
            assert!(!k.motion.menu_closing(now + snip_render::CLOSE));
            if on {
                let area = s.picker_area().unwrap();
                assert_eq!(area.union(&menu), area, "its frames cover the menu");
                assert!(s.deferred);
                assert!(s.parts.iter().any(|r| r.union(&menu) == *r));
                s.frame_clock = Some(closing + snip_render::CLOSE);
                assert_ne!(
                    s.picker_area().unwrap().union(&menu),
                    s.picker_area().unwrap()
                );
            }
        }
    }

    /// A flyout that closes fades out as it slides back, gone for input at once, over its
    /// acrylic until it has, closed while it still opens or once it has settled (its
    /// acrylic went before its fade began); at once with Windows' "Animation effects" off.
    #[test]
    fn a_closed_flyout_fades_out_before_its_acrylic_goes() {
        use std::time::Instant;
        for (on, settled) in [(true, false), (true, true), (false, false)] {
            let e = animated_editor(on);
            let start = Instant::now();
            e.state.borrow_mut().frame_clock = Some(start);
            click(&e, ControlId::Pen);
            click(&e, ControlId::Pen);
            assert_eq!(e.flyout(), Some(FlyoutKind::Pen));
            e.state.borrow_mut().paint_now().unwrap();
            // Escape halfway through the fade, or on the last
            // opening frame. Keep the same time for the first exit frame.
            let now = start
                + if settled {
                    snip_render::FLYOUT_OPEN
                } else {
                    snip_render::MOVING_FADE / 2
                };
            {
                let mut s = e.state.borrow_mut();
                s.frame_clock = Some(now);
                s.paint_now().unwrap();
                assert_eq!(s.flyout_motion.running(now), on && !settled);
            }
            press_key(&e, VK_ESCAPE.0);
            assert_eq!(e.flyout(), None);
            let mut s = e.state.borrow_mut();
            s.paint_now().unwrap();
            let ghost = s.flyout_motion.ghost(now).map(|(f, _)| f.kind);
            assert_eq!(ghost, on.then_some(FlyoutKind::Pen));
            assert_eq!(
                s.flyout_scene.is_some(),
                on && s.acrylic,
                "kept while it fades"
            );
            let gone = now + snip_render::CLOSE;
            assert!(s.flyout_motion.ghost(gone).is_none());
        }
    }

    /// The command row turning into the crop bar: its buttons blend into the crop bar's
    /// over 83 ms as a button into a new look; the row shows at once with the window.
    #[test]
    fn the_command_row_turns_into_the_crop_bar_with_the_bar_s_motion() {
        use std::time::Instant;
        let e = animated_editor(true);
        {
            let mut s = e.state.borrow_mut();
            s.paint_now().unwrap();
            assert!(
                !s.row_motion.running(Instant::now()),
                "at once with the window"
            );
        }
        click(&e, ControlId::Crop);
        let mut s = e.state.borrow_mut();
        // The motion begins in this paint, which can take longer than the motion on a busy PC:
        // looked at from before it and from after its end.
        let now = Instant::now();
        s.paint_now().unwrap();
        let painted = Instant::now();
        assert!(s.row_motion.live(now).is_some(), "the crop bar blends in");
        assert!(
            s.row_motion.ghost(now).is_some(),
            "the command row blends out"
        );
        assert!(
            !s.row_motion
                .running(painted + std::time::Duration::from_millis(83))
        );
    }

    use windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY;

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

    fn only_shape(e: &Editor) -> snip_draw::Shape {
        match e.document().objects().next() {
            Some((_, snip_draw::Object::Shape(s))) => *s,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_short_arrow_resizes_only_at_its_ends_when_zoomed_in() {
        let e = animated_editor(false);
        {
            let mut s = e.state.borrow_mut();
            s.markup
                .choose_tool(Tool::Shape(snip_draw::ShapeKind::Arrow));
            s.zoom_slider_to(MAX_ZOOM);
        }
        let a = over(&e, 198., 150.);
        let b = over(&e, 202., 150.);
        send(&e, WM_LBUTTONDOWN, MK_LBUTTON, a);
        send(&e, WM_LBUTTONUP, 0, b);
        let original = only_shape(&e);
        let mut mid = over(&e, 200., 150.);
        send(&e, WM_LBUTTONDOWN, MK_LBUTTON, mid);
        mid.y += 16;
        send(&e, WM_LBUTTONUP, 0, mid);
        let moved = only_shape(&e);
        assert_eq!(
            (moved.a.y, moved.b.y),
            (original.a.y + 2., original.b.y + 2.)
        );
    }

    #[test]
    fn a_zoomed_out_handle_resizes_from_inside_its_painted_ring() {
        for tool in [ControlId::Shapes, ControlId::Blur] {
            let e = animated_editor(false);
            click(&e, tool);
            send(&e, WM_LBUTTONDOWN, MK_LBUTTON, over(&e, 50., 50.));
            send(&e, WM_LBUTTONUP, 0, over(&e, 350., 250.));
            let before = e.document();
            e.state.borrow_mut().zoom_slider_to(0.1);
            let mut p = over(&e, 350., 250.);
            p.x += 3;
            send(&e, WM_LBUTTONDOWN, MK_LBUTTON, p);
            p.x -= 8;
            send(&e, WM_LBUTTONUP, 0, p);
            let s = e.state.borrow();
            assert_eq!(s.markup.doc.objects().count(), 1);
            let right = match s.markup.selected_object() {
                Some(snip_draw::Object::Shape(shape)) => shape.b.x,
                Some(snip_draw::Object::Blur(blur)) => blur.rect.right,
                other => panic!("missed the {tool:?} handle: {other:?}"),
            };
            assert!((right - 270.5).abs() < 0.01, "{tool:?}: {right}");
            drop(s);
            key(&e, EditorKey::Undo);
            assert!(e.document().objects().eq(before.objects()));
        }
    }

    /// With a shape selected, the arrows move it
    /// by a picture pixel (Ctrl: 10), Alt and the arrows turn it, Shift and the arrows
    /// resize it; each press is an undo step, a held key's repeats join it.
    #[test]
    fn the_arrows_move_turn_and_resize_the_selected_shape() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_LEFT, VK_RIGHT};
        let e = plain_editor(None, false);
        click(&e, ControlId::Shapes);
        let (a, b) = (over(&e, 50.0, 20.0), over(&e, 150.0, 80.0));
        send(&e, WM_LBUTTONDOWN, MK_LBUTTON, a);
        send(&e, WM_MOUSEMOVE, MK_LBUTTON, b);
        send(&e, WM_LBUTTONUP, 0, b);
        let s0 = only_shape(&e);
        press_with(&e, VK_RIGHT, &[], false, false);
        press_with(&e, VK_RIGHT, &[], false, true);
        assert_eq!(only_shape(&e).a.x, s0.a.x + 2.0);
        press_with(&e, VK_LEFT, &[VK_CONTROL], false, false);
        assert_eq!(only_shape(&e).a.x, s0.a.x - 8.0);
        press_with(&e, VK_DOWN, &[VK_SHIFT], false, false);
        let s = only_shape(&e);
        assert_eq!((s.b.y - s.a.y).abs(), (s0.b.y - s0.a.y).abs() + 1.0);
        press_with(&e, VK_RIGHT, &[], true, false);
        assert!((only_shape(&e).angle.to_degrees() - 1.0).abs() < 1e-3);
        // Four presses, four steps (the repeat joined the first).
        for _ in 0..4 {
            key(&e, EditorKey::Undo);
        }
        assert_eq!(only_shape(&e), s0);
        // The shape repainted where it went: the drawing's revision moved.
        let before = e.state.borrow().markup.revision();
        press_with(&e, VK_DOWN, &[], false, false);
        assert_ne!(e.state.borrow().markup.revision(), before);
    }

    fn row_focus(e: &Editor) -> Option<ControlId> {
        e.state.borrow().row_focus
    }

    /// Tab walks the command row's buttons (and back to the picture after the
    /// last), the arrows move along it, Enter or Space presses the focused button; the
    /// focus ring shows in the row's picture.
    #[test]
    fn tab_and_the_arrows_walk_the_command_row_and_enter_presses_the_focused_button() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_LEFT, VK_RIGHT, VK_SPACE, VK_TAB};
        let e = plain_editor(None, false);
        let row = |e: &Editor| e.state.borrow().markup.shown_toolbar().cloned().unwrap();
        let print = |e: &Editor| e.state.borrow().shown_now().bar;
        let unfocused = print(&e);
        press_key(&e, VK_TAB.0);
        let first = row(&e).next_focus(None, false);
        assert_eq!(row_focus(&e), Some(first));
        assert_ne!(print(&e), unfocused, "the focus ring repaints the row");
        press_key(&e, VK_RIGHT.0);
        assert_eq!(row_focus(&e), Some(row(&e).next_focus(Some(first), false)));
        press_key(&e, VK_LEFT.0);
        assert_eq!(row_focus(&e), Some(first));
        // Shift+Tab from the first button: back to the picture.
        press_with(&e, VK_TAB, &[VK_SHIFT], false, false);
        assert_eq!(row_focus(&e), None);
        // Space on the Shapes button chooses the tool, as a click does.
        for _ in 0..40 {
            press_key(&e, VK_TAB.0);
            if row_focus(&e) == Some(ControlId::Shapes) {
                break;
            }
        }
        press_key(&e, VK_SPACE.0);
        assert!(matches!(e.tool(), Tool::Shape(_)), "{:?}", e.tool());
        // A press with the mouse hides the focus.
        send(&e, WM_LBUTTONDOWN, MK_LBUTTON, over(&e, 10.0, 10.0));
        send(&e, WM_LBUTTONUP, 0, over(&e, 10.0, 10.0));
        assert_eq!(row_focus(&e), None);
    }

    /// Enter on
    /// the focused Crop button starts cropping with the crop bar focused; once the focus
    /// is back on the picture, the arrows move the crop area within the picture, Shift
    /// and the arrows resize it, and Enter applies it.
    #[test]
    fn the_arrows_move_and_resize_the_crop_area() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_LEFT, VK_RIGHT, VK_TAB, VK_UP};
        let e = plain_editor(None, false);
        let live = |e: &Editor| e.state.borrow().crop;
        for _ in 0..40 {
            press_key(&e, VK_TAB.0);
            if row_focus(&e) == Some(ControlId::Crop) {
                break;
            }
        }
        press_key(&e, VK_RETURN.0);
        assert_eq!(live(&e), Some(rect(0, 0, 200, 100)));
        let focus = row_focus(&e).expect("the crop bar keeps the focus");
        let bar = e.state.borrow().markup.shown_toolbar().cloned().unwrap();
        assert!(bar.controls.iter().any(|c| c.id == focus), "{focus:?}");
        for _ in 0..40 {
            if row_focus(&e).is_none() {
                break;
            }
            press_key(&e, VK_TAB.0);
        }
        assert_eq!(row_focus(&e), None);
        press_with(&e, VK_LEFT, &[VK_SHIFT, VK_CONTROL], false, false);
        assert_eq!(live(&e), Some(rect(0, 0, 190, 100)));
        press_with(&e, VK_UP, &[VK_SHIFT], false, false);
        assert_eq!(live(&e), Some(rect(0, 0, 190, 99)));
        press_key(&e, VK_RIGHT.0);
        press_key(&e, VK_RIGHT.0);
        assert_eq!(live(&e), Some(rect(2, 0, 192, 99)));
        // Never out of the picture.
        press_with(&e, VK_RIGHT, &[VK_CONTROL], false, false);
        assert_eq!(live(&e), Some(rect(10, 0, 200, 99)));
        press_key(&e, VK_RETURN.0);
        assert_eq!(live(&e), None);
        assert_eq!(e.crop(), Some(rect(10, 0, 200, 99)));
    }

    #[test]
    fn deleting_a_shape_repaints_its_rotation_handle() {
        let e = animated_editor(false);
        click(&e, ControlId::Shapes);
        send(&e, WM_LBUTTONDOWN, MK_LBUTTON, over(&e, 50., 120.));
        send(&e, WM_LBUTTONUP, 0, over(&e, 300., 200.));
        let handle = e.rotation_handle().unwrap();
        let mut s = e.state.borrow_mut();
        let mut screen = s.renderer.offscreen(s.client).unwrap();
        s.paint_into(&mut screen, None).unwrap();
        s.key(EditorKey::Delete);
        s.collect_changes();
        s.paint_into(&mut screen, Some(&s.parts)).unwrap();
        let got = screen.read_back().unwrap();
        s.paint_into(&mut screen, None).unwrap();
        let want = screen.read_back().unwrap();
        let i = (handle.y as usize * s.client.w as usize + handle.x as usize) * 4;
        assert_eq!(
            &got.bgra[i..i + 4],
            &want.bgra[i..i + 4],
            "parts: {:?}",
            s.parts
        );
    }

    /// The context-menu key and Shift+F10 (Windows sends WM_CONTEXTMENU with no
    /// point) open the right-click menu at the selected shape, its first item focused; the
    /// arrows move in it and Enter picks the item.
    #[test]
    fn the_context_menu_key_opens_the_menu_and_the_keys_use_it() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_UP};
        use windows::Win32::UI::WindowsAndMessaging::WM_CONTEXTMENU;
        // The six-row menu opens above a selection near the bottom.
        // Leave room below this shape to check its top-left anchor.
        let e = editor_with_text(pattern(400, 600));
        click(&e, ControlId::Shapes);
        let (a, b) = (over(&e, 50.0, 20.0), over(&e, 150.0, 80.0));
        send(&e, WM_LBUTTONDOWN, MK_LBUTTON, a);
        send(&e, WM_MOUSEMOVE, MK_LBUTTON, b);
        send(&e, WM_LBUTTONUP, 0, b);
        let hwnd = e.state.borrow().hwnd;
        // SAFETY: our own window, on its thread.
        unsafe { SendMessageW(hwnd, WM_CONTEXTMENU, Some(WPARAM(0)), Some(LPARAM(-1))) };
        assert_eq!(
            e.flyout(),
            Some(FlyoutKind::Context {
                delete: true,
                undo: true,
                redo: false
            })
        );
        let flyout_focus = |e: &Editor| e.state.borrow().flyout_focus;
        assert_eq!(flyout_focus(&e), Some(ControlId::MenuCopy));
        // At the shape: its top-left corner inside the shape's box on screen.
        let at = e
            .state
            .borrow()
            .markup
            .flyout
            .as_ref()
            .map(|f| f.rect)
            .unwrap();
        assert!(
            at.left >= a.x && at.left <= b.x && at.top >= a.y && at.top <= b.y,
            "{at:?}"
        );
        // Up from the first item wraps to the last enabled one (Redo is disabled).
        press_key(&e, VK_UP.0);
        assert_eq!(flyout_focus(&e), Some(ControlId::MenuUndo));
        press_key(&e, VK_DOWN.0);
        assert_eq!(flyout_focus(&e), Some(ControlId::MenuCopy));
        press_key(&e, VK_UP.0);
        press_key(&e, VK_RETURN.0);
        assert_eq!(e.flyout(), None);
        assert_eq!(
            e.document().objects().count(),
            0,
            "Undo took the shape away"
        );
    }

    /// The zoom flyout has a slider from "Best fit" to "Maximum zoom". A drag
    /// zooms live about the canvas's centre, the slider follows a zoom made elsewhere, and
    /// with the keyboard focus on it Left and Right step the zoom.
    #[test]
    fn the_zoom_flyout_s_slider_zooms_and_follows_the_zoom() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_LEFT, VK_RIGHT};
        let e = editor_with_text(pattern(400, 300));
        click(&e, ControlId::Zoom);
        let flyout = |e: &Editor| e.state.borrow().markup.flyout.clone().unwrap();
        let f = flyout(&e);
        assert_eq!(f.kind, FlyoutKind::Zoom);
        assert_eq!(f.slider_id(), ControlId::ZoomLevel);
        let s = f.slider.expect("the zoom flyout has a slider");
        assert_eq!((s.min, s.max), (0.0, snip_render::ZOOM_SLIDER_END));
        // Opened fitted, at its "Best fit" end, showing the zoom.
        let fit = e.zoom();
        assert_eq!(s.value, 0.0);
        assert_eq!(f.zoom_percent, Some((fit * 100.0).round() as u32));
        // Dragged past its right end: maximum zoom, the canvas's centre kept.
        let middle = |e: &Editor| {
            let s = e.state.borrow();
            s.picture_at(Point {
                x: s.canvas_centre().x as i32,
                y: s.canvas_centre().y as i32,
            })
        };
        let before = middle(&e);
        let thumb = centre(s.thumb);
        send(&e, WM_LBUTTONDOWN, MK_LBUTTON, thumb);
        let mid = Point {
            x: (s.track.left + s.track.right) / 2,
            y: thumb.y,
        };
        send(&e, WM_MOUSEMOVE, MK_LBUTTON, mid);
        let halfway = e.zoom();
        assert!(halfway > fit && halfway < MAX_ZOOM, "{halfway}");
        let end = Point {
            x: s.track.right + 60,
            y: thumb.y + 40,
        };
        send(&e, WM_MOUSEMOVE, MK_LBUTTON, end);
        send(&e, WM_LBUTTONUP, 0, end);
        assert_eq!(e.zoom(), MAX_ZOOM);
        let after = middle(&e);
        assert!(
            (after.x - before.x).abs() < 1.0 && (after.y - before.y).abs() < 1.0,
            "{before:?} -> {after:?}"
        );
        let f = flyout(&e);
        assert_eq!(f.slider.unwrap().value, snip_render::ZOOM_SLIDER_END);
        assert_eq!(f.zoom_percent, Some(800));
        // Ctrl+minus: the open slider follows.
        key(&e, EditorKey::ZoomOut);
        let s = flyout(&e).slider.unwrap();
        assert!((s.value - zoom_slider_position(e.zoom(), fit)).abs() < 1e-3);
        assert!(s.value < snip_render::ZOOM_SLIDER_END);
        // The keyboard: the slider is the flyout's first stop; Left and Right step the zoom.
        press_key(&e, VK_DOWN.0);
        assert_eq!(e.state.borrow().flyout_focus, Some(ControlId::ZoomLevel));
        let z = e.zoom();
        press_key(&e, VK_LEFT.0);
        assert!((e.zoom() - z / ZOOM_STEP).abs() < 1e-3, "{}", e.zoom());
        press_key(&e, VK_RIGHT.0);
        assert!((e.zoom() - z).abs() < 1e-3);
        assert_eq!(e.state.borrow().flyout_focus, Some(ControlId::ZoomLevel));
        // Down leaves it for the items.
        press_key(&e, VK_DOWN.0);
        assert_eq!(e.state.borrow().flyout_focus, Some(ControlId::ZoomIn));
        assert!((e.zoom() - z).abs() < 1e-3);
    }

    /// The pen flyout's thickness slider is a stop of its Tab order, after
    /// the swatches; Right steps the pen's width live, End and Home send it to the ends.
    #[test]
    fn tab_reaches_the_pen_s_thickness_slider_and_the_keys_set_it() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_END, VK_HOME, VK_RIGHT, VK_TAB};
        let e = plain_editor(None, false);
        let width = |e: &Editor| e.state.borrow().markup.tools.style().pen.1;
        let flyout_focus = |e: &Editor| e.state.borrow().flyout_focus;
        for _ in 0..40 {
            press_key(&e, VK_TAB.0);
            if row_focus(&e) == Some(ControlId::Pen) {
                break;
            }
        }
        // The first press chooses the pen, the second opens its flyout.
        press_key(&e, VK_RETURN.0);
        if e.flyout().is_none() {
            press_key(&e, VK_RETURN.0);
        }
        assert_eq!(e.flyout(), Some(FlyoutKind::Pen));
        for _ in 0..40 {
            if flyout_focus(&e) == Some(ControlId::Thickness) {
                break;
            }
            press_key(&e, VK_TAB.0);
        }
        assert_eq!(flyout_focus(&e), Some(ControlId::Thickness));
        let w = width(&e);
        press_key(&e, VK_RIGHT.0);
        assert_eq!(width(&e), w + 1.0);
        let shown = |e: &Editor| e.state.borrow().markup.flyout.as_ref().unwrap().slider;
        assert_eq!(shown(&e).map(|s| s.value), Some(w + 1.0));
        assert_eq!(flyout_focus(&e), Some(ControlId::Thickness));
        press_key(&e, VK_END.0);
        assert_eq!(width(&e), 12.0);
        press_key(&e, VK_HOME.0);
        assert_eq!(width(&e), 1.0);
        assert_eq!(e.flyout(), Some(FlyoutKind::Pen));
    }

    /// Enter on the focused Undo that empties the history leaves the focus
    /// on Redo, not on the now disabled Undo (WinUI moves it off a disabled control).
    #[test]
    fn undo_disabled_by_its_own_press_hands_the_focus_to_redo() {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_TAB;
        let e = plain_editor(None, false);
        click(&e, ControlId::Shapes);
        let (a, b) = (over(&e, 50.0, 20.0), over(&e, 150.0, 80.0));
        send(&e, WM_LBUTTONDOWN, MK_LBUTTON, a);
        send(&e, WM_MOUSEMOVE, MK_LBUTTON, b);
        send(&e, WM_LBUTTONUP, 0, b);
        for _ in 0..40 {
            press_key(&e, VK_TAB.0);
            if row_focus(&e) == Some(ControlId::Undo) {
                break;
            }
        }
        assert_eq!(row_focus(&e), Some(ControlId::Undo));
        press_key(&e, VK_RETURN.0);
        assert_eq!(e.document().objects().count(), 0);
        assert_eq!(row_focus(&e), Some(ControlId::Redo));
    }

    /// Exercises the REAL `Editor::open_with`, `on_foreground_done`, `ask_close`, and
    /// `close_now` callers over a full-screen game (never bypassing production calls):
    /// 1. Game already in front before show -> routes to helper, never calls `bring_shown`, cancels on close.
    /// 2. Game returns AFTER pre-show check / during `ShowWindow` -> re-validates after show, routes to helper, never calls `bring_shown`.
    /// 3. `on_foreground_done` rechecks foreground ownership AFTER `raise_shown`'s window walks before releasing clip or setting focus.
    /// 4. `ask_close` on an unsaved editor while a game is in front -> routes to helper, never calls synchronous `SetForegroundWindow`.
    #[test]
    fn editor_over_full_screen_game_uses_helper_and_cancels_on_close() {
        use std::cell::Cell;
        const GAME: isize = 0x2001;
        const OTHER: isize = 0x2002;
        thread_local! {
            static IS_FS: Cell<bool> = const { Cell::new(false) };
            static FG: Cell<isize> = const { Cell::new(0) };
            static GAME_RETURNS_ON_SHOW: Cell<bool> = const { Cell::new(false) };
            static FG_LEAVES_IN_RAISE: Cell<bool> = const { Cell::new(false) };
            static BRING_SHOWN_CALLS: Cell<usize> = const { Cell::new(0) };
            static SYNC_SET_FG_CALLS: Cell<usize> = const { Cell::new(0) };
            static FOCUS_CALLS: Cell<usize> = const { Cell::new(0) };
            static CLIP_FREED: Cell<usize> = const { Cell::new(0) };
            static HELPER_REQS: RefCell<Vec<ForegroundRequest>> = const { RefCell::new(Vec::new()) };
        }
        let hooks = EditorForegroundHooks {
            full_screen_app: || IS_FS.get().then_some(GAME),
            foreground: || FG.get(),
            show_window: |_, _| {
                if GAME_RETURNS_ON_SHOW.get() {
                    IS_FS.set(true);
                    FG.set(GAME);
                }
            },
            is_iconic: |_| false,
            is_visible: |_| true,
            set_foreground: |_| {
                SYNC_SET_FG_CALLS.set(SYNC_SET_FG_CALLS.get() + 1);
                true
            },
            set_focus: |_| FOCUS_CALLS.set(FOCUS_CALLS.get() + 1),
            free_clip: || CLIP_FREED.set(CLIP_FREED.get() + 1),
            bring_shown: |_| {
                BRING_SHOWN_CALLS.set(BRING_SHOWN_CALLS.get() + 1);
                snip_win::front::Shown {
                    before: "mock".into(),
                    front: snip_win::ForegroundTry {
                        attach_tried: true,
                        attached: true,
                        set: true,
                        ours: true,
                    },
                    raise: None,
                }
            },
            raise_shown: |_| {
                if FG_LEAVES_IN_RAISE.get() {
                    FG.set(OTHER);
                }
                snip_win::front::Raise {
                    covered_before: Vec::new(),
                    raised: true,
                    covered_after: Vec::new(),
                }
            },
            take_foreground_on_helper: |req| {
                HELPER_REQS.with(|q| q.borrow_mut().push(req));
                true
            },
            describe_window: |_| "SDL_app deadlock.exe".into(),
        };
        let reset = || {
            IS_FS.set(false);
            FG.set(0);
            GAME_RETURNS_ON_SHOW.set(false);
            FG_LEAVES_IN_RAISE.set(false);
            BRING_SHOWN_CALLS.set(0);
            SYNC_SET_FG_CALLS.set(0);
            FOCUS_CALLS.set(0);
            CLIP_FREED.set(0);
            HELPER_REQS.with(|q| q.borrow_mut().clear());
        };
        snip_win::set_dpi_awareness().unwrap();
        let make_opts = || EditorOptions {
            show: true,
            auto_copy: false,
            ..EditorOptions::default()
        };

        // 1. Game already in front before ShowWindow -> helper queued, no bring_shown, close cancels token.
        reset();
        IS_FS.set(true);
        FG.set(GAME);
        let e1 = Editor::open_with_hooks(
            Arc::new(Bitmap::new(Size { w: 200, h: 100 })),
            None,
            make_opts(),
            hooks,
            &|| true,
        )
        .unwrap();
        assert_eq!(
            BRING_SHOWN_CALLS.get(),
            0,
            "must never call sync bring_shown over game"
        );
        let req1 = HELPER_REQS
            .with(|q| q.borrow_mut().pop())
            .expect("Editor::open_with over game must queue helper");
        assert_eq!(req1.expected_foreground, GAME);
        assert!(req1.token.is_live());
        e1.state.borrow_mut().close_now();
        assert!(
            !req1.token.is_live(),
            "closing the editor must cancel any in-flight foreground helper token"
        );

        // 2. Game returns AFTER pre-show check (during ShowWindow) -> re-validated after show, helper queued, no bring_shown.
        reset();
        IS_FS.set(false);
        FG.set(OTHER);
        GAME_RETURNS_ON_SHOW.set(true);
        let e2 = Editor::open_with_hooks(
            Arc::new(Bitmap::new(Size { w: 200, h: 100 })),
            None,
            make_opts(),
            hooks,
            &|| true,
        )
        .unwrap();
        assert_eq!(
            BRING_SHOWN_CALLS.get(),
            0,
            "game returning between pre-show check and bring_shown must not run sync bring_shown"
        );
        let req2 = HELPER_REQS
            .with(|q| q.borrow_mut().pop())
            .expect("post-show game detection must route to helper");
        assert_eq!(req2.expected_foreground, GAME);

        // 3. `on_foreground_done` rechecks foreground ownership AFTER `raise_shown`'s window walks.
        FG.set(req2.hwnd);
        FG_LEAVES_IN_RAISE.set(true);
        e2.state.borrow_mut().on_foreground_done(req2.wparam, true);
        assert_eq!(
            CLIP_FREED.get(),
            0,
            "clip must NOT be released if foreground left during raise_shown's window walks"
        );
        assert_eq!(FOCUS_CALLS.get(), 0);

        // When foreground stays ours after raise_shown, clip and focus proceed.
        FG_LEAVES_IN_RAISE.set(false);
        assert!(
            e2.state
                .borrow_mut()
                .queue_foreground_on_helper(GAME, "game".into())
        );
        let req3 = HELPER_REQS.with(|q| q.borrow_mut().pop()).unwrap();
        FG.set(req3.hwnd);
        e2.state.borrow_mut().on_foreground_done(req3.wparam, true);
        assert_eq!(CLIP_FREED.get(), 1);
        assert_eq!(FOCUS_CALLS.get(), 1);

        // 4. Unsaved editor `ask_close` over a full-screen game routes through helper, never sync SetForegroundWindow.
        e2.mark_modified_for_tests();
        assert!(e2.is_modified());
        IS_FS.set(true);
        FG.set(GAME);
        SYNC_SET_FG_CALLS.set(0);
        HELPER_REQS.with(|q| q.borrow_mut().clear());
        let closed = e2.ask_close();
        assert!(!closed, "unsaved editor stays open showing the prompt");
        assert!(e2.asking());
        assert_eq!(
            SYNC_SET_FG_CALLS.get(),
            0,
            "ask_close over a full-screen game must never call synchronous SetForegroundWindow"
        );
        let req4 = HELPER_REQS
            .with(|q| q.borrow_mut().pop())
            .expect("ask_close over game must queue foreground switch on helper");
        assert_eq!(req4.expected_foreground, GAME);
        e2.state.borrow_mut().close_now();
    }

    /// Pass 5 Finding 4:
    /// 1. When a game was in front before ShowWindow and the user switched to another app
    ///    during ShowWindow, skip takeover completely (never queue helper against the foreign
    ///    app and never call sync bring_shown to steal focus from it). Same for ask_close.
    /// 2. A stale helper reply with an older generation must not remove or discard a newer
    ///    pending acquisition request.
    #[test]
    fn editor_skips_foreign_switch_during_show_and_ignores_stale_generation_reply() {
        let events = crate::logging::events(check_foreign_switch_and_stale_reply);
        for action in ["show", "ask_close"] {
            let message = format!("during {action}; skipping takeover");
            let fields = events
                .lines()
                .find_map(|line| line.split_once(&message))
                .expect("foreign switch logged")
                .1;
            assert!(
                !fields.contains("21845") && !fields.contains("26214"),
                "{fields}"
            );
        }
    }

    fn check_foreign_switch_and_stale_reply() {
        use std::cell::Cell;
        const GAME: isize = 0x5555;
        const FOREIGN: isize = 0x6666;
        thread_local! {
            static IS_FS: Cell<bool> = const { Cell::new(false) };
            static FG: Cell<isize> = const { Cell::new(0) };
            static SWITCH_TO_FOREIGN_ON_SHOW: Cell<bool> = const { Cell::new(false) };
            static BRING_SHOWN_CALLS: Cell<usize> = const { Cell::new(0) };
            static SYNC_SET_FG_CALLS: Cell<usize> = const { Cell::new(0) };
            static CLIP_FREED: Cell<usize> = const { Cell::new(0) };
            static FOCUS_CALLS: Cell<usize> = const { Cell::new(0) };
            static HELPER_REQS: RefCell<Vec<snip_win::ForegroundRequest>> = const { RefCell::new(Vec::new()) };
        }
        let reset = || {
            IS_FS.set(false);
            FG.set(0);
            SWITCH_TO_FOREIGN_ON_SHOW.set(false);
            BRING_SHOWN_CALLS.set(0);
            SYNC_SET_FG_CALLS.set(0);
            CLIP_FREED.set(0);
            FOCUS_CALLS.set(0);
            HELPER_REQS.with(|q| q.borrow_mut().clear());
        };
        let hooks = EditorForegroundHooks {
            full_screen_app: || IS_FS.get().then_some(GAME),
            foreground: || FG.get(),
            show_window: |_, _| {
                if SWITCH_TO_FOREIGN_ON_SHOW.get() {
                    IS_FS.set(false);
                    FG.set(FOREIGN);
                }
            },
            is_iconic: |_| true,
            set_foreground: |_| {
                SYNC_SET_FG_CALLS.set(SYNC_SET_FG_CALLS.get() + 1);
                true
            },
            bring_shown: |hwnd| {
                BRING_SHOWN_CALLS.set(BRING_SHOWN_CALLS.get() + 1);
                FG.set(hwnd);
                snip_win::front::Shown {
                    front: snip_win::ForegroundTry {
                        ours: true,
                        attach_tried: false,
                        attached: false,
                        set: true,
                    },
                    before: "foreign".into(),
                    raise: None,
                }
            },
            raise_shown: |_| snip_win::front::Raise {
                raised: true,
                covered_before: Vec::new(),
                covered_after: Vec::new(),
            },
            is_visible: |_| true,
            set_focus: |_| FOCUS_CALLS.set(FOCUS_CALLS.get() + 1),
            free_clip: || CLIP_FREED.set(CLIP_FREED.get() + 1),
            describe_window: |h| format!("hwnd={h:#x}"),
            take_foreground_on_helper: |req| {
                HELPER_REQS.with(|q| q.borrow_mut().push(req));
                true
            },
        };
        let make_opts = || EditorOptions {
            show: true,
            ..EditorOptions::default()
        };

        // 1. Game was in front before ShowWindow; foreign app took over during ShowWindow.
        reset();
        IS_FS.set(true);
        FG.set(GAME);
        SWITCH_TO_FOREIGN_ON_SHOW.set(true);
        let e = Editor::open_with_hooks(
            Arc::new(Bitmap::new(Size { w: 200, h: 100 })),
            None,
            make_opts(),
            hooks,
            &|| true,
        )
        .unwrap();
        assert!(
            HELPER_REQS.with(|q| q.borrow().is_empty()),
            "must not queue helper takeover against a foreign app after Alt+Tab during ShowWindow"
        );
        assert_eq!(
            BRING_SHOWN_CALLS.get(),
            0,
            "must not call sync bring_shown against a foreign app after Alt+Tab during ShowWindow"
        );

        // 2. Same foreign switch during ask_close's SW_RESTORE must skip takeover too.
        e.mark_modified_for_tests();
        IS_FS.set(true);
        FG.set(GAME);
        SWITCH_TO_FOREIGN_ON_SHOW.set(true);
        let closed = e.ask_close();
        assert!(!closed);
        assert!(
            HELPER_REQS.with(|q| q.borrow().is_empty()),
            "ask_close must not queue helper takeover against a foreign app"
        );
        assert_eq!(
            SYNC_SET_FG_CALLS.get(),
            0,
            "ask_close must not call sync SetForegroundWindow against a foreign app"
        );

        // 3. Stale helper reply (older generation) must not discard a newer pending acquisition.
        SWITCH_TO_FOREIGN_ON_SHOW.set(false);
        IS_FS.set(true);
        FG.set(GAME);
        assert!(
            e.state
                .borrow_mut()
                .queue_foreground_on_helper(GAME, "prior".into())
        );
        let prior = HELPER_REQS.with(|q| q.borrow_mut().pop()).unwrap();
        let _ = e.ask_close();
        let current = HELPER_REQS
            .with(|q| q.borrow_mut().pop())
            .expect("ask_close over game queues a newer helper generation");
        assert_ne!(prior.wparam, current.wparam);

        // Deliver the stale reply first: must be ignored without dropping `current`.
        e.state.borrow_mut().on_foreground_done(prior.wparam, true);
        assert_eq!(CLIP_FREED.get(), 0);
        assert_eq!(FOCUS_CALLS.get(), 0);

        // Now deliver the current reply with our editor in front: must focus and free clip.
        FG.set(current.hwnd);
        e.state
            .borrow_mut()
            .on_foreground_done(current.wparam, true);
        assert_eq!(
            CLIP_FREED.get(),
            1,
            "stale reply must not discard the current editor acquisition's clip release"
        );
        assert_eq!(
            FOCUS_CALLS.get(),
            1,
            "stale reply must not discard the current editor acquisition's focus"
        );

        // 4. Finding 2: real helper worker sees FOREIGN during backoff and aborts; even if GAME
        // returns before `on_foreground_done`, the editor reads `req.reply` and aborts without
        // retrying, focusing, or freeing clip.
        struct BackoffForeignOps {
            reads: std::collections::VecDeque<isize>,
        }
        impl snip_win::TestForegroundOps for BackoffForeignOps {
            fn get_foreground(&mut self) -> isize {
                self.reads.pop_front().unwrap_or(FOREIGN)
            }
            fn is_window_visible(&mut self, _hwnd: isize) -> bool {
                true
            }
            fn window_thread(&mut self, _hwnd: isize) -> u32 {
                200
            }
            fn current_thread(&self) -> u32 {
                100
            }
            fn attach_thread_input(&mut self, _from: u32, _to: u32, _attach: bool) -> bool {
                true
            }
            fn set_foreground(&mut self, _hwnd: isize) -> bool {
                false
            }
            fn sleep(&mut self, _d: std::time::Duration) {}
        }
        HELPER_REQS.with(|q| q.borrow_mut().clear());
        CLIP_FREED.set(0);
        FOCUS_CALLS.set(0);
        FG.set(GAME);
        assert!(
            e.state
                .borrow_mut()
                .queue_foreground_on_helper(GAME, "backoff-foreign".into())
        );
        let req = HELPER_REQS
            .with(|q| q.borrow_mut().pop())
            .expect("editor queued helper request");
        // Pre-check sees GAME, attach fails/returns false, backoff sees FOREIGN -> worker aborts
        // and records FOREIGN in `req.reply`.
        let mut ops = BackoffForeignOps {
            reads: std::collections::VecDeque::from([GAME, GAME, GAME, FOREIGN]),
        };
        let (set, post, observed) = snip_win::run_foreground_helper_for_test(&req, &mut ops);
        assert!(!set);
        assert!(post, "worker must still post reply on foreign abort");
        assert_eq!(observed, FOREIGN);
        assert_eq!(
            req.reply.load().map(|r| r.observed_foreground),
            Some(FOREIGN)
        );
        // Game returns before the UI processes `on_foreground_done`: editor must NOT retry.
        FG.set(GAME);
        e.state.borrow_mut().on_foreground_done(req.wparam, set);
        assert!(
            HELPER_REQS.with(|q| q.borrow().is_empty()),
            "editor must not retry after worker observed foreign switch during backoff"
        );
        assert_eq!(CLIP_FREED.get(), 0);
        assert_eq!(FOCUS_CALLS.get(), 0);

        e.state.borrow_mut().close_now();
    }

    /// Pass 7 Finding 4 (`p6_editor_zero_race`): the full-screen verdict and verified HWND travel
    /// together (`Option<isize>`) and pass through the shared `decide_editor_foreground` guard.
    /// Seeing null, then GAME passing the check, then OTHER after ShowWindow/SW_RESTORE must
    /// skip takeover completely (never queue helper against OTHER and never run sync bring_shown).
    #[test]
    fn editor_full_screen_verdict_binds_exact_hwnd_and_rejects_zero_race() {
        use std::cell::Cell;
        const GAME: isize = 0x2001;
        const OTHER: isize = 0x2002;
        const EDITOR: isize = 0x2003;
        thread_local! {
            static FG: Cell<isize> = const { Cell::new(0) };
            static BRING_SHOWN_CALLS: Cell<usize> = const { Cell::new(0) };
            static SYNC_SET_FG_CALLS: Cell<usize> = const { Cell::new(0) };
            static HELPER_REQS: RefCell<Vec<ForegroundRequest>> = const { RefCell::new(Vec::new()) };
        }
        // Unit check on the shared guard: null/game/other and post-show mismatch never target OTHER.
        assert_eq!(
            decide_editor_foreground(EDITOR, Some(GAME), OTHER, || None, || OTHER),
            EditorForegroundDecision::Skip
        );
        assert_eq!(
            decide_editor_foreground(EDITOR, Some(GAME), 0, || None, || 0),
            EditorForegroundDecision::Skip
        );
        assert_eq!(
            decide_editor_foreground(EDITOR, None, OTHER, || Some(GAME), || OTHER),
            EditorForegroundDecision::Skip
        );
        assert_eq!(
            decide_editor_foreground(EDITOR, Some(GAME), GAME, || None, || GAME),
            EditorForegroundDecision::HelperThread { game_hwnd: GAME }
        );

        let hooks = EditorForegroundHooks {
            full_screen_app: || {
                FG.set(GAME);
                Some(GAME)
            },
            foreground: || FG.get(),
            show_window: |_, _| {
                FG.set(OTHER);
            },
            is_iconic: |_| true,
            is_visible: |_| true,
            set_foreground: |_| {
                SYNC_SET_FG_CALLS.set(SYNC_SET_FG_CALLS.get() + 1);
                true
            },
            set_focus: |_| {},
            free_clip: || {},
            bring_shown: |_| {
                BRING_SHOWN_CALLS.set(BRING_SHOWN_CALLS.get() + 1);
                snip_win::front::Shown {
                    before: "mock".into(),
                    front: snip_win::ForegroundTry {
                        attach_tried: true,
                        attached: true,
                        set: true,
                        ours: true,
                    },
                    raise: None,
                }
            },
            raise_shown: |_| snip_win::front::Raise {
                covered_before: Vec::new(),
                raised: true,
                covered_after: Vec::new(),
            },
            take_foreground_on_helper: |req| {
                HELPER_REQS.with(|q| q.borrow_mut().push(req));
                true
            },
            describe_window: |_| "mock".into(),
        };
        snip_win::set_dpi_awareness().unwrap();
        FG.set(0);
        BRING_SHOWN_CALLS.set(0);
        SYNC_SET_FG_CALLS.set(0);
        HELPER_REQS.with(|q| q.borrow_mut().clear());
        let ed = Editor::open_with_hooks(
            Arc::new(Bitmap::new(Size { w: 200, h: 100 })),
            None,
            EditorOptions {
                show: true,
                auto_copy: false,
                ..EditorOptions::default()
            },
            hooks,
            &|| true,
        )
        .unwrap();
        assert!(
            HELPER_REQS.with(|q| q.borrow().is_empty()),
            "editor must not queue helper against OTHER after null->GAME->OTHER race"
        );
        assert_eq!(BRING_SHOWN_CALLS.get(), 0);

        // Same race during `ask_close` on an unsaved editor must also skip takeover.
        ed.mark_modified_for_tests();
        FG.set(0);
        let closed = ed.ask_close();
        assert!(!closed);
        assert!(
            HELPER_REQS.with(|q| q.borrow().is_empty()),
            "ask_close must not queue helper against OTHER after null->GAME->OTHER race"
        );
        assert_eq!(SYNC_SET_FG_CALLS.get(), 0);
        ed.state.borrow_mut().close_now();
    }

    fn trace_dir(tag: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn flushed_trace(e: &Editor, file: &Path) -> String {
        if let Some(trace) = e.state.borrow_mut().trace.as_mut() {
            trace.flush();
        }
        std::fs::read_to_string(file).unwrap()
    }

    fn trace_rows(text: &str) -> impl Iterator<Item = Vec<&str>> {
        text.lines()
            .filter(|l| !l.starts_with('#') && !l.starts_with("window,"))
            .map(|l| l.split(',').collect())
    }

    fn markup_intervals(text: &str) -> Vec<&str> {
        trace_rows(text)
            .filter(|r| r.get(2).copied() == Some("markup"))
            .filter_map(|r| r.get(11).copied())
            .collect()
    }

    // Advance the pacer's clock by hand so the timing is independent of test speed.
    fn pacer_now(e: &Editor) -> Instant {
        e.state.borrow().pacer_clock.unwrap()
    }

    /// Starts the pacer's clock, moved by hand from then on, at a frame just presented. Else
    /// the last present would be the window's first paint, on the real clock: on a slow run
    /// the pacer takes the time since for an idle gap and asks the real compositor whether
    /// VRR still runs.
    fn start_pacer(s: &mut State) -> Instant {
        let now = Instant::now();
        s.pacer_clock = Some(now);
        s.pacer.note_present(now);
        now
    }

    fn advance_pacer(e: &Editor, ms: u64) {
        let mut s = e.state.borrow_mut();
        s.pacer_clock = s.pacer_clock.map(|t| t + Duration::from_millis(ms));
    }

    fn paced_frame(e: &Editor, signal: HANDLE) {
        e.on_frame_timed(Some(signal), pacer_now(e), None);
    }

    fn paint_if_waiting(e: &Editor) {
        if let Some(h) = e.frame_waits() {
            paced_frame(e, h);
        }
    }

    /// The editor's per-window presentation trace records painted frames (markup strokes,
    /// pan, and wheel) with input counts and timestamps, flushes on release/close, and stays
    /// off by default.
    #[test]
    fn editor_presentation_trace_records_frames_and_flushes() {
        let dir = trace_dir("snip-core-editor-trace");
        let file = dir.join("editor-trace.csv");

        let e = plain_editor(None, false);
        assert!(e.state.borrow().trace.is_none(), "off unless configured");
        e.state.borrow_mut().trace = Some(EditorTrace::for_path_for_test(
            file.clone(),
            vblank_guard::qpc_freq(),
            7,
        ));
        click(&e, ControlId::Pen);
        let a = over(&e, 40.0, 20.0);
        let b = over(&e, 140.0, 70.0);
        send(&e, WM_LBUTTONDOWN, MK_LBUTTON, a);
        send(&e, WM_MOUSEMOVE, MK_LBUTTON, b);
        send(&e, WM_LBUTTONUP, 0, b);
        assert!(file.exists(), "flushed on mouse release");
        let text = std::fs::read_to_string(&file).unwrap();
        let mut lines = text.lines();
        assert_eq!(lines.next(), Some(crate::frame_trace::EDITOR_COLUMNS));
        let session = lines.next().expect("session header");
        assert!(session.starts_with("# editor_session window=7 qpc_freq="));
        let data: Vec<&str> = lines.collect();
        assert!(!data.is_empty(), "at least one traced frame");
        let cols = crate::frame_trace::EDITOR_COLUMNS.split(',').count();
        for row in &data {
            assert_eq!(row.split(',').count(), cols, "row={row}");
        }
        assert!(
            data.iter().any(|r| r.contains(",markup,")),
            "records markup stroke frames: {data:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// When the editor runs over a stretched VRR display, input-driven changed frames after a
    /// gap past `1.25 * nominal_period` present immediately (`sync_interval = 0`), while fast
    /// moves inside that window defer cleanly to `frame_waitable` (`sync_interval = 1`),
    /// fixed-rate desktops stay untouched, `WM_DISPLAYCHANGE` clears VRR, and idle leaves zero
    /// pending waits.
    #[test]
    fn editor_vrr_pacing_uses_rate_limited_immediate_presents_without_idle_wakeups() {
        let dir = trace_dir("snip-core-editor-vrr");
        let file = dir.join("editor-vrr.csv");

        let e = animated_editor_with_text(false);
        let freq = vblank_guard::qpc_freq();
        let p240 = Duration::from_nanos(4_166_667);
        let p60_ticks = (freq as f64 / 60.0).round() as i64;
        let waitable = {
            let mut s = e.state.borrow_mut();
            s.pacer.set_nominal_for_test(Some(p240));
            start_pacer(&mut s);
            s.trace = Some(EditorTrace::for_path_for_test(file.clone(), freq, 11));
            s.paint_now().unwrap();
            s.show = true;
            // Two 60 Hz VRR swap-chain samples for the two stretched waits below.
            s.stretch_samples.push_back((
                Some(snip_render::SwapSample {
                    present_count: 1,
                    present_refresh_count: 100,
                    sync_refresh_count: 100,
                    sync_qpc: 1_000_000,
                }),
                None,
            ));
            s.stretch_samples.push_back((
                Some(snip_render::SwapSample {
                    present_count: 2,
                    present_refresh_count: 101,
                    sync_refresh_count: 101,
                    sync_qpc: 1_000_000 + p60_ticks,
                }),
                None,
            ));
            s.target.as_ref().and_then(Target::frame_waitable).unwrap()
        };
        click(&e, ControlId::Pen);
        if e.frame_waits().is_some() {
            paced_frame(&e, waitable);
        }
        assert!(
            !e.state.borrow().pacer.is_vrr_active(),
            "ordinary clicks stay fixed-rate"
        );

        let a = over(&e, 40.0, 40.0);
        let b = over(&e, 80.0, 50.0);
        let c = over(&e, 120.0, 60.0);
        let d = over(&e, 160.0, 70.0);
        let f_pt = over(&e, 190.0, 75.0);
        send(&e, WM_LBUTTONDOWN, MK_LBUTTON, a);
        if e.frame_waits().is_some() {
            paced_frame(&e, waitable);
        }
        // Two consecutive stretched waits (> 1.35 * 4.167 ms) confirm VRR via the 60 Hz samples.
        send(&e, WM_MOUSEMOVE, MK_LBUTTON, b);
        advance_pacer(&e, 8);
        paced_frame(&e, waitable);
        send(&e, WM_MOUSEMOVE, MK_LBUTTON, c);
        advance_pacer(&e, 8);
        paced_frame(&e, waitable);
        assert!(e.state.borrow().pacer.is_vrr_active(), "VRR confirmed");

        // Move immediately inside the 7.3 ms VRR drag interval coalesces onto the lazy
        // drag cooldown timer (sync_interval = 0) instead of interleaving frame_waitable
        // (sync_interval = 1).
        send(&e, WM_MOUSEMOVE, MK_LBUTTON, d);
        let cd_h = e
            .frame_waits()
            .expect("coalesced fast VRR move arms cooldown timer");
        assert_ne!(
            cd_h, waitable,
            "fast move inside VRR drag interval must not interleave frame_waitable"
        );
        let cd_due = e.state.borrow().pacer.cooldown_deadline().unwrap();
        e.state.borrow_mut().pacer_clock = Some(cd_due);
        e.on_frame_timed(Some(cd_h), cd_due, None);
        assert!(e.frame_waits().is_none(), "cooldown cleared after paint");

        // Move past the 7.3 ms gap presents immediately with sync_interval = 0.
        advance_pacer(&e, 9);
        send(&e, WM_MOUSEMOVE, MK_LBUTTON, f_pt);
        assert!(
            e.frame_waits().is_none(),
            "move past VRR drag interval presented immediately"
        );
        send(&e, WM_LBUTTONUP, 0, f_pt);
        paint_if_waiting(&e);
        assert!(e.frame_waits().is_none(), "no idle waits once stroke ends");

        // WM_DISPLAYCHANGE clears VRR mode cleanly.
        send(&e, WM_DISPLAYCHANGE, 0, Point { x: 0, y: 0 });
        assert!(
            !e.state.borrow().pacer.is_vrr_active(),
            "display change resets VRR state"
        );

        let text = std::fs::read_to_string(&file).unwrap();
        let rows: Vec<_> = trace_rows(&text).collect();
        let input_sync0 = rows
            .iter()
            .any(|r| r.get(3).copied() == Some("input") && r.get(11).copied() == Some("0"));
        let signal_sync0 = rows
            .iter()
            .any(|r| r.get(3).copied() == Some("signal") && r.get(11).copied() == Some("0"));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            input_sync0,
            "expected input-triggered immediate present (sync_interval=0) past 1.25x gap"
        );
        assert!(
            !signal_sync0,
            "signal wakes must stay sync_interval=1 under VRR"
        );
    }

    #[track_caller]
    fn seed_vrr(s: &mut State, now: Instant, freq: i64, hz: f64) {
        let stretched = (freq as f64 / hz).round() as u64;
        assert!(s.pacer.observe_stretch(
            now,
            None,
            Some(compositor_stats::DetailedCounts {
                frame: 10,
                presents: 10,
                refreshes: 10,
                vblank_duration: stretched,
                presented_time: 1_000_000,
            }),
            freq,
        ));
    }

    /// Under confirmed VRR, continuous animations (such as zoom glide) must pace on the swap
    /// chain's `frame_waitable` with `sync_interval = 1` rather than spinning a cooldown timer
    /// at 240 Hz with `sync_interval = 0` (which drops >55% of frames when DWM is capped by an
    /// unoccluded VRR game), while holding `anim_boost` until settled.
    #[test]
    fn editor_vrr_animations_stay_waitable_and_never_spin_sync0() {
        let dir = trace_dir("snip-ed-vrr-anim");
        let file = dir.join("trace.csv");
        let e = animated_editor_with_text(true);
        let freq = vblank_guard::qpc_freq();
        let waitable = {
            let mut s = e.state.borrow_mut();
            s.pacer
                .set_nominal_for_test(Some(Duration::from_nanos(4_166_667)));
            let now = start_pacer(&mut s);
            s.frame_clock = Some(now);
            s.trace = Some(EditorTrace::for_path_for_test(file.clone(), freq, 12));
            s.paint_now().unwrap();
            s.show = true;
            seed_vrr(&mut s, now, freq, 60.0);
            s.target.as_ref().and_then(Target::frame_waitable).unwrap()
        };
        // Trigger zoom glide (Ctrl+=): the next frame is a continuous animation tick.
        press_with(
            &e,
            windows::Win32::UI::Input::KeyboardAndMouse::VK_OEM_PLUS,
            &[VK_CONTROL],
            false,
            false,
        );
        let h = e.frame_waits().expect("zoom glide waits for next frame");
        assert_eq!(
            h, waitable,
            "VRR animations must pace on frame_waitable, not a 240 Hz cooldown timer"
        );
        // Step one animation frame and settle.
        {
            let mut s = e.state.borrow_mut();
            let now = s.frame_clock.unwrap();
            if let Some(g) = &mut s.zoom_glide {
                g.since = now - Duration::from_secs(1);
            }
            s.zoom_chip_motion = Appearing::new(snip_render::TIP, false, |_, _| true);
        }
        e.on_frame(Some(h));
        assert!(
            e.frame_waits().is_none(),
            "zero idle wakeups once animation settles"
        );
        assert!(
            e.state.borrow().anim_boost.is_none(),
            "anim_boost must drop once the VRR animation settles"
        );
        let text = flushed_trace(&e, &file);
        let _ = std::fs::remove_dir_all(&dir);
        let anim_syncs: Vec<&str> = trace_rows(&text)
            .filter(|r| r.get(3).copied() != Some("input") && r.get(3).copied() != Some("direct"))
            .filter_map(|r| r.get(11).copied())
            .collect();
        assert!(
            !anim_syncs.is_empty() && anim_syncs.iter().all(|&s| s == "1"),
            "non-input animation wakes must use sync_interval=1; got {anim_syncs:?}"
        );
    }

    /// Failing-first test: under confirmed VRR, rapid 250 Hz pen drag moves inside the minimum
    /// VRR present interval must coalesce onto a lazy one-shot cooldown timer and present with
    /// `sync_interval = 0` rather than falling onto `frame_waitable` with `sync_interval = 1`
    /// (interleaving `Present(0)` and `Present(1)` on a `FLIP_SEQUENTIAL` swap chain causes a
    /// 40-56 frame / >300 ms DWM presentation backlog). Ending the drag must disarm the cooldown
    /// timer immediately so animations return cleanly to `frame_waitable`.
    #[test]
    fn editor_vrr_fast_drag_never_interleaves_sync1_or_leaks_waitable_credits() {
        let dir = trace_dir("snip-ed-vrr-no-interleave");
        let file = dir.join("trace.csv");
        let e = animated_editor_with_text(false);
        let freq = vblank_guard::qpc_freq();
        let waitable = {
            let mut s = e.state.borrow_mut();
            s.pacer
                .set_nominal_for_test(Some(Duration::from_nanos(4_166_667)));
            start_pacer(&mut s);
            s.trace = Some(EditorTrace::for_path_for_test(file.clone(), freq, 32));
            s.paint_now().unwrap();
            s.show = true;
            let now = s.pacer_clock.unwrap();
            seed_vrr(&mut s, now, freq, 60.0);
            s.target.as_ref().and_then(Target::frame_waitable).unwrap()
        };

        click(&e, ControlId::Pen);
        paint_if_waiting(&e);

        let p0 = over(&e, 40.0, 40.0);
        let p1 = over(&e, 70.0, 50.0);
        let p2 = over(&e, 100.0, 60.0);
        let p3 = over(&e, 130.0, 70.0);
        send(&e, WM_LBUTTONDOWN, MK_LBUTTON, p0);
        paint_if_waiting(&e);

        // First move after a >8 ms gap presents immediately with sync_interval = 0.
        advance_pacer(&e, 9);
        send(&e, WM_MOUSEMOVE, MK_LBUTTON, p1);
        assert!(
            e.frame_waits().is_none(),
            "post-gap VRR drag move presents immediately"
        );

        // Rapid move inside the 7.3 ms VRR drag interval must coalesce on the cooldown timer,
        // NOT on frame_waitable (which would interleave a non-discardable sync_interval = 1 frame).
        send(&e, WM_MOUSEMOVE, MK_LBUTTON, p2);
        let wait_h = e
            .frame_waits()
            .expect("coalesced rapid VRR drag move must wait for cooldown");
        assert_ne!(
            wait_h, waitable,
            "coalesced rapid VRR drag move must not wait on frame_waitable or interleave sync_interval = 1"
        );
        // Firing the cooldown handle at its deadline paints with sync_interval = 0 and clears the wait.
        let cd_due = e.state.borrow().pacer.cooldown_deadline().unwrap();
        e.state.borrow_mut().pacer_clock = Some(cd_due);
        e.on_frame_timed(Some(wait_h), cd_due, None);
        assert!(
            e.frame_waits().is_none(),
            "cooldown timer must disarm after painting the coalesced drag frame"
        );

        // Another rapid move followed immediately by WM_LBUTTONUP must disarm the cooldown timer.
        send(&e, WM_MOUSEMOVE, MK_LBUTTON, p3);
        send(&e, WM_LBUTTONUP, 0, p3);
        if let Some(h) = e.frame_waits() {
            assert_eq!(
                h, waitable,
                "post-drag animation must wait on frame_waitable, not the drag cooldown timer"
            );
            paced_frame(&e, h);
        }

        let text = flushed_trace(&e, &file);
        let _ = std::fs::remove_dir_all(&dir);
        let markup_syncs = markup_intervals(&text);
        assert!(
            markup_syncs.len() >= 2 && markup_syncs.iter().all(|&s| s == "0"),
            "confirmed-VRR markup drag frames must never interleave sync_interval=1; got {markup_syncs:?}"
        );
    }

    /// Failing-first test: while a VRR drag cooldown timer is armed, a foreign window's wake
    /// (with a ready swap chain) and an early wait timeout must not paint early, cancel the
    /// cooldown, consume waitable credits, or interleave `sync_interval = 1`. Once the cooldown
    /// deadline passes, a timeout fallback must still present with `sync_interval = 0`.
    #[test]
    fn editor_vrr_armed_cooldown_ignores_foreign_wakes_and_early_timeouts() {
        let dir = trace_dir("snip-ed-vrr-foreign-wake");
        let file = dir.join("trace.csv");
        let e = animated_editor_with_text(false);
        let freq = vblank_guard::qpc_freq();
        let waitable = {
            let mut s = e.state.borrow_mut();
            // 80 ms nominal -> 80 ms VRR drag cooldown interval so Move 1 retires onto
            // `frame_waitable` well before the cooldown deadline expires.
            s.pacer
                .set_nominal_for_test(Some(Duration::from_millis(80)));
            start_pacer(&mut s);
            s.trace = Some(EditorTrace::for_path_for_test(file.clone(), freq, 33));
            s.paint_now().unwrap();
            s.show = true;
            let now = s.pacer_clock.unwrap();
            seed_vrr(&mut s, now, freq, 5.0);
            s.target.as_ref().and_then(Target::frame_waitable).unwrap()
        };

        click(&e, ControlId::Pen);
        paint_if_waiting(&e);

        let p0 = over(&e, 40.0, 40.0);
        let p1 = over(&e, 75.0, 50.0);
        let p2 = over(&e, 115.0, 62.0);
        send(&e, WM_LBUTTONDOWN, MK_LBUTTON, p0);
        paint_if_waiting(&e);

        // Wait past 80 ms so Move 1 presents immediately with sync_interval = 0.
        advance_pacer(&e, 90);
        send(&e, WM_MOUSEMOVE, MK_LBUTTON, p1);
        assert!(
            e.frame_waits().is_none(),
            "post-gap VRR drag move presents immediately"
        );

        // Let Move 1 retire so `frame_waitable` holds a ready credit while still well inside
        // the 80 ms cooldown interval.
        assert!(
            e.state
                .borrow_mut()
                .target
                .as_mut()
                .unwrap()
                .wait_for_signal()
        );
        advance_pacer(&e, 25);

        // Rapid move inside the 80 ms cooldown interval arms the drag cooldown timer.
        send(&e, WM_MOUSEMOVE, MK_LBUTTON, p2);
        let cd_h = e
            .frame_waits()
            .expect("rapid VRR move inside interval must arm drag cooldown");
        assert_ne!(cd_h, waitable);

        let taken_before = e.state.borrow().target.as_ref().unwrap().signals_taken();

        // 1. Foreign window wake (e.g. a toast or second editor) with our swap chain ready
        //    must NOT paint early, must NOT cancel cooldown, and must NOT consume credits.
        let foreign = HANDLE(0x1234 as *mut std::ffi::c_void);
        assert_ne!(foreign, cd_h);
        assert_ne!(foreign, waitable);
        e.on_frame_timed(Some(foreign), pacer_now(&e), None);
        assert_eq!(
            e.frame_waits(),
            Some(cd_h),
            "foreign wake must leave armed drag cooldown exclusive"
        );
        assert_eq!(
            e.state.borrow().target.as_ref().unwrap().signals_taken(),
            taken_before,
            "foreign wake must not drain swap-chain credits while cooldown is armed"
        );

        // 2. Early timeout (`None`, e.g. 1 ms OCR poll limit) before the cooldown deadline
        //    must also leave cooldown armed without painting early or consuming credits.
        e.on_frame_timed(None, pacer_now(&e), None);
        assert_eq!(
            e.frame_waits(),
            Some(cd_h),
            "early timeout before cooldown deadline must not bypass drag pacing"
        );
        assert_eq!(
            e.state.borrow().target.as_ref().unwrap().signals_taken(),
            taken_before,
            "early timeout must not drain swap-chain credits while cooldown is armed"
        );

        // 3. Once the cooldown deadline has elapsed, a timeout fallback must fire the frame
        //    with sync_interval = 0 and drain the swap chain's ready credit.
        advance_pacer(&e, 70);
        e.on_frame_timed(None, pacer_now(&e), None);
        assert!(
            e.frame_waits().is_none(),
            "past-deadline timeout fallback must paint and disarm cooldown"
        );
        let taken_after = e.state.borrow().target.as_ref().unwrap().signals_taken();
        assert!(
            taken_after > taken_before,
            "swap chain had a ready credit ({taken_before} -> {taken_after}) that foreign/early wakes left untouched"
        );

        send(&e, WM_LBUTTONUP, 0, p2);
        paint_if_waiting(&e);
        let text = flushed_trace(&e, &file);
        let _ = std::fs::remove_dir_all(&dir);
        let markup_syncs = markup_intervals(&text);
        assert!(
            markup_syncs.len() >= 2 && markup_syncs.iter().all(|&s| s == "0"),
            "foreign wake and timeout fallback must never interleave sync_interval=1; got {markup_syncs:?}"
        );
    }

    /// Failing-first test: an unchanged cooldown timer tick must only keep `frame_in_hand`
    /// when `Target::frame_ready()` actually drained a swap-chain credit, never banking a
    /// fictitious credit when the drain took zero signals.
    #[test]
    fn editor_vrr_unchanged_cooldown_tick_tracks_credits_without_banking_fictitious_signal() {
        let e = animated_editor_with_text(false);
        let freq = vblank_guard::qpc_freq();
        {
            let mut s = e.state.borrow_mut();
            s.pacer
                .set_nominal_for_test(Some(Duration::from_nanos(4_166_667)));
            start_pacer(&mut s);
            s.paint_now().unwrap();
            s.show = true;
            let now = s.pacer_clock.unwrap();
            seed_vrr(&mut s, now, freq, 60.0);
        }

        click(&e, ControlId::Pen);
        paint_if_waiting(&e);

        let p0 = over(&e, 40.0, 40.0);
        let p1 = over(&e, 90.0, 55.0);
        send(&e, WM_LBUTTONDOWN, MK_LBUTTON, p0);
        paint_if_waiting(&e);

        // Present one VRR frame, its credit held back: the swap chain has none, whenever the
        // display takes that frame.
        advance_pacer(&e, 10);
        send(&e, WM_MOUSEMOVE, MK_LBUTTON, p1);
        let (taken_empty, cd_h) = {
            let mut s = e.state.borrow_mut();
            s.target.as_mut().unwrap().hold_signals_back(true);
            assert!(
                !s.target.as_mut().unwrap().frame_ready(),
                "swap chain must have zero remaining waitable credits"
            );
            s.frame_in_hand = false;
            s.whole = false;
            s.parts.clear();
            s.schedule_pending = true;
            s.deferred = true;
            let now = s.pacer_clock.unwrap();
            let cd = s.pacer.arm_drag_cooldown(now).unwrap();
            (s.target.as_ref().unwrap().signals_taken(), cd)
        };

        // Cooldown fires at its deadline with zero credits available and nothing changed -> must
        // NOT bank a fictitious credit in `frame_in_hand`.
        let cd_due = e.state.borrow().pacer.cooldown_deadline().unwrap();
        e.state.borrow_mut().pacer_clock = Some(cd_due);
        e.on_frame_timed(Some(cd_h), cd_due, None);
        {
            let s = e.state.borrow();
            assert_eq!(
                s.target.as_ref().unwrap().signals_taken(),
                taken_empty,
                "drain must report zero credits taken when waitable was empty"
            );
            assert!(
                !s.frame_in_hand,
                "unchanged cooldown tick with zero drained credits must not bank frame_in_hand"
            );
        }

        // Now present another frame, wait for a real retirement credit to land on `frame_waitable`,
        // and fire an unchanged cooldown tick -> the drain takes >= 1 real credit, so
        // `frame_in_hand` MUST preserve that real credit.
        e.state
            .borrow_mut()
            .target
            .as_mut()
            .unwrap()
            .hold_signals_back(false);
        let p2 = over(&e, 140.0, 70.0);
        advance_pacer(&e, 10);
        send(&e, WM_MOUSEMOVE, MK_LBUTTON, p2);
        let (taken_ready, cd_h2) = {
            let mut s = e.state.borrow_mut();
            assert!(s.target.as_mut().unwrap().wait_for_signal());
            s.frame_in_hand = false;
            s.whole = false;
            s.parts.clear();
            s.schedule_pending = true;
            s.deferred = true;
            let now = s.pacer_clock.unwrap();
            let cd = s.pacer.arm_drag_cooldown(now).unwrap();
            (s.target.as_ref().unwrap().signals_taken(), cd)
        };
        let cd_due2 = e.state.borrow().pacer.cooldown_deadline().unwrap();
        e.state.borrow_mut().pacer_clock = Some(cd_due2);
        e.on_frame_timed(Some(cd_h2), cd_due2, None);
        {
            let s = e.state.borrow();
            assert!(
                s.target.as_ref().unwrap().signals_taken() > taken_ready,
                "unchanged cooldown tick should drain the real retirement credit"
            );
            assert!(
                s.frame_in_hand,
                "unchanged cooldown tick that actually drained a credit must preserve frame_in_hand"
            );
        }
        send(&e, WM_LBUTTONUP, 0, p2);
    }

    /// Failing-first test: if VRR ends mid-drag without a display mode change or a 150 ms
    /// idle pause (e.g. a borderless game exits behind the editor during continuous drawing),
    /// periodic active rechecks must detect sustained nominal refresh and lift the 137 Hz
    /// throttle back to `frame_waitable` within a bounded time.
    #[test]
    fn editor_vrr_mid_drag_return_to_fixed_refresh_lifts_throttle() {
        let e = animated_editor_with_text(false);
        let freq = vblank_guard::qpc_freq();
        let p240_ticks = (freq as f64 / 240.0).round() as u64;
        let p88_ticks = (freq as f64 / 88.0).round() as u64;
        let waitable = {
            let mut s = e.state.borrow_mut();
            s.pacer
                .set_nominal_for_test(Some(Duration::from_nanos(4_166_667)));
            start_pacer(&mut s);
            s.paint_now().unwrap();
            s.show = true;
            let now = s.pacer_clock.unwrap();
            seed_vrr(&mut s, now, freq, 60.0);
            // Queue deterministic compositor snapshots:
            // 1. Seed snapshot at t=0.
            // 2. After 250 ms: still 88 Hz VRR (22 refreshes) -> must stay VRR.
            // 3. After 500 ms: restored fixed 240 Hz (60 refreshes) -> 1st fixed window.
            // 4. After 750 ms: sustained fixed 240 Hz (60 more refreshes) -> lifts VRR mid-drag.
            let t0 = 10_000_000u64;
            let t1 = t0 + 22 * p88_ticks;
            let t2 = t1 + 60 * p240_ticks;
            let t3 = t2 + 60 * p240_ticks;
            for (r, pt) in [(100u32, t0), (122, t1), (182, t2), (242, t3)] {
                s.recheck_samples
                    .push_back(Some(compositor_stats::DetailedCounts {
                        frame: u64::from(r),
                        presents: r,
                        refreshes: r,
                        vblank_duration: p240_ticks,
                        presented_time: pt,
                    }));
            }
            s.target.as_ref().and_then(Target::frame_waitable).unwrap()
        };

        click(&e, ControlId::Pen);
        paint_if_waiting(&e);
        let p0 = over(&e, 30.0, 40.0);
        send(&e, WM_LBUTTONDOWN, MK_LBUTTON, p0);
        paint_if_waiting(&e);

        // Continuously drag for up to 1.1 s with 10 ms gaps (never triggering the 150 ms idle
        // recheck and sending no WM_DISPLAYCHANGE). Early moves stay on the VRR cooldown timer;
        // once sustained 240 Hz samples arrive, VRR must clear mid-drag and return to waitable.
        let started = pacer_now(&e);
        let mut step = 0i32;
        let mut lifted_at = None;
        while pacer_now(&e).saturating_duration_since(started) < Duration::from_millis(1_100) {
            step += 1;
            let x = 40.0 + ((step * 3) % 160) as f32;
            let y = 45.0 + ((step * 2) % 40) as f32;
            send(&e, WM_MOUSEMOVE, MK_LBUTTON, over(&e, x, y));
            if let Some(h) = e.frame_waits() {
                if !e.state.borrow().pacer.is_vrr_active() {
                    assert_eq!(
                        h, waitable,
                        "once VRR lifts mid-drag, drag must immediately return to frame_waitable"
                    );
                    lifted_at = Some(pacer_now(&e).saturating_duration_since(started));
                    paced_frame(&e, h);
                    break;
                }
                assert_ne!(h, waitable, "while VRR is still active, stay on cooldown");
                let due = e
                    .state
                    .borrow()
                    .pacer
                    .cooldown_deadline()
                    .unwrap_or_else(|| pacer_now(&e));
                e.state.borrow_mut().pacer_clock = Some(due);
                e.on_frame_timed(Some(h), due, None);
            }
            advance_pacer(&e, 10);
        }
        send(&e, WM_LBUTTONUP, 0, p0);
        assert!(
            lifted_at.is_some(),
            "continuous drag without a 150 ms pause must lift VRR throttle within bounded time once 240 Hz returns"
        );
        assert!(
            !e.state.borrow().pacer.is_vrr_active(),
            "VRR must be cleared after sustained 240 Hz active rechecks"
        );
    }

    /// Failing-first test: if drag cooldown timer `H` wakes `MsgWaitForMultipleObjectsEx` at
    /// `woke`, and queued messages drained before `on_frame_timed` present immediately and rearm
    /// the same handle `H` for a later deadline (via either a second queued move or an
    /// overlapping fade animation), delivering the saved `(Some(H), woke)` must NOT consume
    /// the newly armed deadline or trigger a second interval-zero paint in the same turn.
    #[test]
    fn editor_vrr_consumed_cooldown_wake_does_not_fire_rearmed_cooldown_early() {
        let e = animated_editor_with_text(false);
        let freq = vblank_guard::qpc_freq();
        {
            let mut s = e.state.borrow_mut();
            s.pacer
                .set_nominal_for_test(Some(Duration::from_millis(40)));
            start_pacer(&mut s);
            s.paint_now().unwrap();
            s.show = true;
            let now = s.pacer_clock.unwrap();
            seed_vrr(&mut s, now, freq, 5.0);
        }

        click(&e, ControlId::Pen);
        paint_if_waiting(&e);

        let p0 = over(&e, 30.0, 40.0);
        let p1 = over(&e, 60.0, 48.0);
        let p2 = over(&e, 90.0, 56.0);
        let p3 = over(&e, 120.0, 64.0);
        let p4 = over(&e, 150.0, 72.0);
        let p5 = over(&e, 180.0, 80.0);
        send(&e, WM_LBUTTONDOWN, MK_LBUTTON, p0);
        paint_if_waiting(&e);

        // Present p1 immediately, then arm cooldown timer H on rapid move p2.
        advance_pacer(&e, 45);
        send(&e, WM_MOUSEMOVE, MK_LBUTTON, p1);
        assert!(e.frame_waits().is_none());
        send(&e, WM_MOUSEMOVE, MK_LBUTTON, p2);
        let h = e.frame_waits().expect("rapid move must arm cooldown H");
        let d1 = e
            .state
            .borrow()
            .pacer
            .cooldown_deadline()
            .expect("cooldown deadline d1");

        // Case A: timer H expires and wakes the loop at `woke`. Before `on_frame_timed` runs,
        // queued moves p3 (due -> presents immediately) and p4 (rearms H -> new deadline d2)
        // are drained.
        advance_pacer(&e, 45);
        let woke = pacer_now(&e);
        send(&e, WM_MOUSEMOVE, MK_LBUTTON, p3);
        assert!(e.frame_waits().is_none(), "due move p3 presented directly");
        send(&e, WM_MOUSEMOVE, MK_LBUTTON, p4);
        assert_eq!(e.frame_waits(), Some(h), "p4 rearms the same handle H");
        let d2 = e
            .state
            .borrow()
            .pacer
            .cooldown_deadline()
            .expect("rearmed deadline d2");
        assert!(d2 > d1, "new cooldown deadline must advance past d1");
        let presents_after_drain = e
            .state
            .borrow()
            .target
            .as_ref()
            .unwrap()
            .last_present_count();

        // Deliver the saved wake `(Some(h), woke)` from before the message drain: d2 must survive
        // and no second present may occur in this turn.
        e.on_frame_timed(Some(h), woke, None);
        assert_eq!(
            e.frame_waits(),
            Some(h),
            "stale timer wake must not consume the newly armed cooldown H"
        );
        assert_eq!(
            e.state.borrow().pacer.cooldown_deadline(),
            Some(d2),
            "newly armed deadline d2 must survive delivery of the stale wake"
        );
        assert_eq!(
            e.state
                .borrow()
                .target
                .as_ref()
                .unwrap()
                .last_present_count(),
            presents_after_drain,
            "stale timer wake must not trigger a second present in the same turn"
        );

        // Case B: overlapping fade during drag rearms H inside `paint_now_with` when queued move
        // p5 presents immediately after `woke2`.
        advance_pacer(&e, 45);
        let woke2 = pacer_now(&e);
        {
            let mut s = e.state.borrow_mut();
            s.animations = true;
            // The toast still comes in, however long the frame after it takes.
            s.frame_clock = Some(woke2);
            s.show_toast(ToastKind::Problem, "saved".into());
        }
        send(&e, WM_MOUSEMOVE, MK_LBUTTON, p5);
        assert_eq!(
            e.frame_waits(),
            Some(h),
            "overlapping fade after p5 present rearms H"
        );
        let d3 = e
            .state
            .borrow()
            .pacer
            .cooldown_deadline()
            .expect("fade-rearmed deadline d3");
        assert!(d3 > d2);
        let presents_after_fade_drain = e
            .state
            .borrow()
            .target
            .as_ref()
            .unwrap()
            .last_present_count();

        e.on_frame_timed(Some(h), woke2, None);
        assert_eq!(
            e.frame_waits(),
            Some(h),
            "stale timer wake must not consume the fade-rearmed cooldown H"
        );
        assert_eq!(
            e.state.borrow().pacer.cooldown_deadline(),
            Some(d3),
            "fade-rearmed deadline d3 must survive delivery of the stale wake"
        );
        assert_eq!(
            e.state
                .borrow()
                .target
                .as_ref()
                .unwrap()
                .last_present_count(),
            presents_after_fade_drain,
            "stale timer wake must not trigger a second present over an active fade"
        );

        // A genuine wake at or after `d3` DOES fire and present.
        e.on_frame_timed(Some(h), d3 + Duration::from_millis(1), None);
        assert!(
            e.state
                .borrow()
                .target
                .as_ref()
                .unwrap()
                .last_present_count()
                > presents_after_fade_drain,
            "genuine due cooldown wake must still present"
        );
        send(&e, WM_LBUTTONUP, 0, p5);
    }

    /// An opening flyout and a toast coming in end at a frame that shows them whole: all of
    /// a frame, what it paints and whether another follows, is worked out at one time. The
    /// frames' clock runs an hour ahead here, so anything of a frame that read the real one
    /// would never move.
    #[test]
    fn an_opening_flyout_and_a_toast_come_to_rest_whole() {
        const HOUR: Duration = Duration::from_secs(3_600);
        let e = animated_editor(true);
        let clock = std::cell::Cell::new(Instant::now() + HOUR);
        let picture = || {
            let s = e.state.borrow();
            let size = s.target.as_ref().unwrap().size();
            let mut whole = s.renderer.offscreen(size).unwrap();
            s.paint_into(&mut whole, None).unwrap();
            whole.read_back().unwrap()
        };
        for toast in [false, true] {
            snip_render::assert_last_frame_is_settled(
                if toast {
                    "the editor's toast"
                } else {
                    "the editor's flyout"
                },
                Duration::from_secs(1),
                &(1.0, 1.0),
                || {
                    // Each run its own ten seconds, the one before long over.
                    clock.set(clock.get() + Duration::from_secs(10));
                    e.state.borrow_mut().frame_clock = Some(clock.get());
                    if toast {
                        let mut s = e.state.borrow_mut();
                        s.toast = None;
                        s.show_toast(ToastKind::Note, "There was no text detected".into());
                    } else {
                        if e.flyout().is_some() {
                            press_key(&e, VK_ESCAPE.0);
                            e.state.borrow_mut().paint_now().unwrap();
                            clock.set(clock.get() + Duration::from_secs(1));
                            e.state.borrow_mut().frame_clock = Some(clock.get());
                            e.state.borrow_mut().paint_now().unwrap();
                        }
                        click(&e, ControlId::Pen);
                        if e.flyout().is_none() {
                            click(&e, ControlId::Pen);
                        }
                        assert_eq!(e.flyout(), Some(FlyoutKind::Pen));
                    }
                    (true, clock.get())
                },
                |first, now| {
                    let mut s = e.state.borrow_mut();
                    s.frame_clock = Some(now);
                    if !std::mem::take(first) && !s.deferred {
                        return None;
                    }
                    s.present_immediate_next = true;
                    s.paint_now().unwrap();
                    Some(if toast {
                        let t = s.toast_shown().unwrap();
                        assert!(t.opacity < 255 || t.offset == 0);
                        (f32::from(t.opacity) / 255.0, 1.0)
                    } else {
                        s.flyout_appear()
                            .map_or((1.0, 1.0), |a| (a.opacity, a.slide))
                    })
                },
            );
            // And so it paints: as with "Animation effects" off.
            let last = picture();
            e.state.borrow_mut().animations_changed(false);
            assert!(picture() == last, "toast: {toast}");
            e.state.borrow_mut().animations_changed(true);
            if !toast {
                press_key(&e, VK_ESCAPE.0);
            }
        }
    }
}
