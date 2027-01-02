//! The editor window: a normal window with Windows' own title
//! bar and caption buttons, Mica behind it, the command row and the
//! picture with its drawing, zoom, crop and colour picker.
//!
//! **Look.** The window has `WS_EX_NOREDIRECTIONBITMAP`, its frame extended over the whole
//! client area and DWM's main-window backdrop (`snip_win::apply_mica`); the client area is
//! a paced, premultiplied DirectComposition swap chain, clear where the Mica shows (the
//! command row) and painted elsewhere. If Windows refuses Mica, the client area
//! paints the base colour itself.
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
use snip_output::{ClipTicket, SaveOutcome};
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
    command_row_min_width, editor_picker_bar, flatten_image, magnifier, measure_toast_text,
    paint_bar_toast, paint_bar_with, paint_canvas_faded, paint_chip_with, paint_command_row,
    paint_crop_with, paint_flyout_with, paint_list, paint_picture_edge_faded, paint_picture_shadow,
    paint_selection_frame, paint_text_layer_faded, paint_tooltip_tabular, paint_tooltip_with,
    selection_marks_reach, start_flatten_image, toast_gone, toast_leaves, toast_moving,
    tooltip_above, tooltip_for,
};
use snip_settings::{ImageFormat, PickerCopyFormat};
use snip_text::{QR_TEXT_COPIED, Recognised, WordIndex};
use snip_win::message_data::{client_cursor_pos, client_point, track_leave};
use snip_win::{
    CloseChoice, ForegroundGate, ForegroundReplySlot, ForegroundRequest, MovePoint, WinError,
    take_foreground_on_helper,
};
use tracing::{debug, info, warn};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{ClientToScreen, ScreenToClient, ValidateRect};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, SetFocus, VK_CONTROL, VK_ESCAPE, VK_RETURN, VK_SHIFT, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ClipCursor, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetForegroundWindow,
    GetWindowLongPtrW, HCURSOR, HTCLIENT, IDC_ARROW, IDC_IBEAM, IDC_SIZEALL, IDC_SIZENESW,
    IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, IsIconic, IsWindowVisible, KillTimer, LoadCursorW,
    MINMAXINFO, PostMessageW, SHOW_WINDOW_CMD, SW_HIDE, SW_RESTORE, SW_SHOW, SW_SHOWNA,
    SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOZORDER, SetCursor, SetForegroundWindow, SetTimer,
    SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow, USER_TIMER_MINIMUM, WA_INACTIVE,
    WM_ACTIVATE, WM_APP, WM_CANCELMODE, WM_CAPTURECHANGED, WM_CHAR, WM_CLOSE, WM_CONTEXTMENU,
    WM_DISPLAYCHANGE, WM_DPICHANGED, WM_ERASEBKGND, WM_EXITSIZEMOVE, WM_GETMINMAXINFO,
    WM_GETOBJECT, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN,
    WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_POWERBROADCAST,
    WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR, WM_SETTINGCHANGE, WM_SIZE, WM_SYSCOLORCHANGE,
    WM_SYSKEYDOWN, WM_THEMECHANGED, WM_TIMER, WS_EX_APPWINDOW, WS_EX_NOREDIRECTIONBITMAP,
    WS_OVERLAPPEDWINDOW,
};
use windows::core::{HSTRING, PCWSTR, w};

use crate::app::CopyEnd;
use crate::compositor_stats;
use crate::editor::{
    ArrowMods, AutoCopy, EditorKey, MAX_ZOOM, ZOOM_STEP, Zoom, canvas_area, centred, clamp_pan,
    crop_handle_at, drag_crop, editor_key, fit_viewport, notches, shown_rect, window_size,
    window_title, zoom_at_slider, zoom_slider_position,
};
use crate::frame_trace::{EditorTrace, EditorTraceKind, EditorTraceRow, EditorTrigger};
use crate::markup::{InkTrail, Markup, PointerKind, Route, TipTarget, text_tools_for};
use crate::overlay_window::win;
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
    CopyText, MK_LBUTTON, PendingText, copy_text_then, key_down, open_address_now,
};

#[cfg(test)]
mod cases_tests;
mod frame;
mod keys;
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

mod closing;
mod foreground;
mod frames;
mod handle;
mod input;
mod output;
mod painting;
mod picker;
mod scan_text;
mod toast;
mod view;
mod window_changes;
#[cfg(test)]
use foreground::{EditorForegroundDecision, decide_editor_foreground};
use foreground::{EditorForegroundHooks, EditorForegroundPending, WM_EDITOR_FOREGROUND_DONE};
use frames::{Shown, over_bar, own_renderer};
use handle::single_layout;
use output::{
    Answers, CopyConfirmation, CopyImage, RowRead, SaveRevision, Saving, SharedOutput,
    copy_image_now,
};
pub(crate) use output::{SaveInput, save_failed_text};
use painting::FlyoutScene;
use picker::{PaintedKey, PickerBar, picker_colour};
use scan_text::Scan;
use toast::ShownToast;
use view::ZoomGlide;

const CLASS: PCWSTR = w!("snip editor");
/// Posted by the clipboard's thread and the recognition thread: an answer waits in
/// [`Answers`].
const WM_EDITOR_WAKE: u32 = WM_APP + 0x51;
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
/// See [`SAVE_FAILED`]: `ErrorCopyToClipboard`.
const COPY_FAILED: &str = "Couldn\u{2019}t copy that image.";
/// As the two above, for "Pin to screen".
pub(crate) const PIN_FAILED: &str = "Couldn\u{2019}t pin that image.";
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

/// Where a drag of the crop rectangle started.
#[derive(Debug, Clone, Copy)]
struct CropDrag {
    handle: Handle,
    from: PointF,
    original: Rect,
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
    save_as_format: ImageFormat,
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
    /// Whether the picker's bar was made ahead for its first frame.
    #[cfg(test)]
    picker_first_frame: Option<bool>,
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

/// An editor window on one picture. Dropping it closes the window (unsaved changes are
/// dropped: Core asks before that, see [`Editor::needs_save_on_exit`]).
pub struct Editor {
    state: Box<RefCell<State>>,
    share: Option<Box<(u64, snip_win::share::Job)>>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a QR chip's fade layer has to hold: its panel and the panel's shadow, which paints
/// up to 33 DIP past it at any scale; `reach` is [`SHADOW_REACH_DIP`] in pixels, as the
/// chips' repainted areas have it. A layer left unbounded is made as large as the canvas.
fn chip_layer(c: &Chip, reach: i32) -> RectF {
    RectF::from(c.rect.grow(reach))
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
            WM_EXITSIZEMOVE => {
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
                    self.note_burst_settled();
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
            // Alt+Space belongs to the window menu, even with a control focused.
            WM_SYSKEYDOWN if wp.0 == usize::from(VK_SPACE.0) && lp.0 & (1 << 29) != 0 => None,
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
}

#[cfg(test)]
mod tests;
