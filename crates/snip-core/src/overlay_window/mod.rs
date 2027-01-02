//! The overlay windows: one hidden, topmost window per monitor, each with its swap chain,
//! made once and kept. A capture only paints the frozen picture into them
//! and shows them.
//!
//! Everything here runs on the UI thread, which owns the renderer, its device context and
//! the frozen textures. The windows reach their shared state through a pointer in
//! `GWLP_USERDATA`; a message that arrives while the state is busy (sent by a Windows call
//! made from inside a handler) gets Windows' default handling.

use std::cell::{Cell, Ref, RefCell};
use std::rc::Rc;
use std::sync::{Arc, OnceLock, mpsc};
use std::time::{Duration, Instant};

use snip_capture::{
    CleanPicture, CleanRequest, Frozen, LumaGrid, LumaReadback, Readback, start_luma_read,
    window_rects_snapshot,
};
use snip_draw::{Document, Effect, Style, default_style};
use snip_geometry::{
    Handle, MIN_DRAG_PX, Outcome, SAMPLE_LEN_DIP, SnapAxes, SnapGate, WindowInfo, add_part,
    dip_to_px, snap_edges_on, snap_start_point,
};
use snip_geometry::{Layout, Mode, Monitor, Point, PointF, Pointer, Rect, Region, Selection, Size};
use snip_render::{
    Backdrop, Backend, Bar, BarAnimations, BarResponse, Chip, ColorFormat, CompositorClock,
    ControlId, ControlState, CopiedCheck, DIM_DARK_CENTER, FlyoutLooks, Footprint, Image, Layers,
    LensMotion, LensZoom, MarkupView, MenuKey, Motion, OverlayView, Presence, RecordAction,
    Renderer, START_OVER_AGAIN_HINT, START_OVER_HINT, SelectionAnimations, SnapGuides, TIP, Target,
    ToolKeys, Tooltip, capture_bar, color_picker_bar_for, dim_for_theme, extractor_bar,
    prepare_flyout, prepare_overlay_with, prepare_picker_overlay, warm_up,
};
use snip_settings::{MagnifierMode, PickerCopyFormat, RectangleZones, ZonesLight};
use snip_win::message_data::{client_point, cursor_pos};
use snip_win::{MovePoint, OverlayKey, PriorityBoost, WinError, is_modifier};

use tracing::{info, warn};
use windows::Win32::Foundation::{E_INVALIDARG, HANDLE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Direct3D11::ID3D11Device;
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::ValidateRect;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemServices::MK_CONTROL;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, ReleaseCapture, SetCapture, VK_CONTROL, VK_DELETE, VK_DOWN, VK_ESCAPE, VK_LCONTROL,
    VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL, VK_RETURN, VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_SPACE,
    VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ClipCursor, CreateWindowExW, DefWindowProcW, DestroyWindow, GWL_EXSTYLE, GWLP_USERDATA,
    GetForegroundWindow, GetQueueStatus, GetWindowLongPtrW, HCURSOR, HTCLIENT, HWND_TOPMOST,
    IDC_ARROW, IDC_CROSS, IDC_IBEAM, IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE,
    IDC_SIZEWE, IsIconic, IsWindow, IsWindowVisible, KillTimer, LoadCursorW, MA_NOACTIVATE,
    PostMessageW, QS_INPUT, SET_WINDOW_POS_FLAGS, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_SHOWWINDOW, SetCursor, SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos,
    WA_INACTIVE, WINDOW_STYLE, WM_ACTIVATE, WM_ACTIVATEAPP, WM_APP, WM_CANCELMODE,
    WM_CAPTURECHANGED, WM_CHAR, WM_CLOSE, WM_DISPLAYCHANGE, WM_DPICHANGED,
    WM_DWMCOLORIZATIONCOLORCHANGED, WM_ERASEBKGND, WM_GETOBJECT, WM_INPUT, WM_KEYDOWN, WM_KEYUP,
    WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MOUSEACTIVATE, WM_MOUSEHWHEEL,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCHITTEST, WM_PAINT, WM_POWERBROADCAST, WM_RBUTTONDOWN,
    WM_RBUTTONUP, WM_SETCURSOR, WM_SETTINGCHANGE, WM_SYSCHAR, WM_SYSCOLORCHANGE, WM_SYSKEYDOWN,
    WM_SYSKEYUP, WM_THEMECHANGED, WM_TIMER, WNDCLASSEXW, WS_EX_NOACTIVATE,
    WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WindowFromPoint,
};
use windows::core::{PCWSTR, w};

use crate::frame_pacing::{DragFrames, FadeFrames, HighlightTiming};
use crate::frame_trace::{self, FrameTrace, GuardLook};
use crate::late_latch::{self, LatchTimer};
use crate::markup::{
    InkTrail, Markup, PointerKind, Route, StripStep, TipTarget, strip_step, text_tools_for,
};
use crate::picker::Picker;
use crate::pointer_watch::{Look, PointerWatch};
use crate::scan_state::ScanState;
use crate::text_actions::{TextActions, TextSink, TextState, remove_all_redactions};
use crate::tool_memory::ToolMemory;
use crate::vblank_guard::{self, VblankClock};
use crate::win_input::{
    CopyText, MK_LBUTTON, PendingText, copy_text_then, ctrl_held, is_arrow, key_down,
    open_address_now, release_looks,
};

mod cursor_trap;
mod extractor;
mod fade;
mod focus;
use focus::{CommitToken, DragEvent, Front, Opening, RestoreAt, ResultSlot};
mod hand_back;
mod hint;
mod hug;
mod keyboard;
mod line;
mod logging;
mod loupe;
mod magnet_motion;
mod misclick;
mod narrator;
mod nudge;
mod owned;
mod paint;
use paint::frame_drawn;
mod picker;
mod prefix;
mod record;
mod scan;
mod screenshot_pointer;
mod selection_line;
mod shell;
mod slow_pointer;
use shell::{
    DismissStep, DismissView, Handover, ShellAnimHold, ShellCheck, ShellDismiss, dismiss_step,
};
mod access_keys;
mod toolbar_keys;
mod tooltips;
mod underlay;
mod zone_log;
mod zones;

mod commands;
mod cursor;
mod frames;
mod handle;
mod magnetic;
mod messages;
mod pointer;
mod session;
mod shell_wait;
mod show;
mod window_setup;
use access_keys::{AccessKeys, is_alt};
use commands::{capture_drawing, is_ctrl, is_shift, log_unfocused_button, press_look};
use cursor::{Shape, apply_system_cursor_win32, system_cursor};
pub(crate) use frames::FrameTurn;
use frames::{Deferral, Go, Latch, LatchKind, Taker, deferred_name, flush_trace};
pub(crate) use handle::paints_first;
use magnetic::{MagneticPixels, MagneticState, SnapTrigger};
use messages::window_proc;
use pointer::{PendingGamePointer, Press, over_controls};
use session::{
    DragRead, PickerDim, Scan, Stage, StartedOver, invalidate_analysis, session_dim_opacity,
};
use shell_wait::{WatchStep, arm_shell_check, watch_step};
pub(crate) use show::CaptureSource;
use show::{post_overlay, prepare_on, settled_view};
use window_setup::{
    SystemLook, bind_for_show, commit_idle_releases, place_window, register_class,
    release_cursor_clip, restore_foreground_window, set_ex_style, set_no_activate, window_at,
    window_shown,
};
pub(crate) use zones::ZoneProvider;
#[cfg(test)]
pub(crate) use zones::retained::Parts;
pub(crate) use zones::retained::{Picker as SpotPicker, Retained};
use zones::{WM_OVERLAY_ZONES, ZoneHover};

use logging::log_drag;
use misclick::{
    bar_away, has_work, holds_back, locks_move, over_capture_bar, press_starts_selection,
};
use scan::{chip_at, chip_look, shown_chips};

use extractor::Extraction;
pub use extractor::ExtractorOptions;

/// How the overlay ended.
#[derive(Clone)]
pub enum OverlayResult {
    /// Copy this region: released with Quick markup off, or Enter, Ctrl+C or Copy; with
    /// the drawing made on it, if any (virtual-desktop pixels, cut to the region when
    /// flattened).
    Copy(Region, Option<Document>),
    /// Copy the flattened selection as one temporary PNG file.
    CopyPngFile(Region, Option<Document>),
    /// Save this region as a file: Ctrl+S or Save as; with its drawing, as for `Copy`.
    SaveAs(Region, Option<Document>),
    /// Pin this region to the screen; with its drawing, as for `Copy`. Never copied to the
    /// clipboard.
    Pin(Region, Option<Document>),
    /// The colour picker's value was clicked, or a colour was clicked in the picker opened
    /// by its key: copy `colour`'s value to the clipboard and say "Colour copied", with
    /// its swatch and value, on the monitor of `at` (the picker's bar, or the pixel
    /// clicked).
    ColorCopied {
        /// The colour and the format of its value, such as `#FF3B30` or
        /// `rgb(255, 59, 48)` ([`snip_render::ToastColour::value`]).
        colour: snip_render::ToastColour,
        /// The picker's bar or the pixel clicked, in virtual-desktop pixels.
        at: Rect,
    },
    /// The Text extractor found the area's text with "Automatically copy
    /// text" on: copy `text` to the clipboard and say "Text copied" on the monitor of
    /// `at`, the extractor's bar. The picture itself is never copied.
    TextCopied {
        /// All the area's text, one line with "Remove line breaks" on. Never logged.
        text: String,
        /// The extractor's bar, in virtual-desktop pixels.
        at: Rect,
    },
    /// Start (or Enter) on the Record side: record this. The overlay's
    /// windows are already left out of captures.
    Record(crate::record_flow::RecordSelection),
    /// Esc, Close, Discard, or something other than the user closed it ([`CloseReason`]).
    Cancelled,
}

impl std::fmt::Debug for OverlayResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OverlayResult::Copy(r, d) => f.debug_tuple("Copy").field(r).field(d).finish(),
            OverlayResult::CopyPngFile(r, d) => {
                f.debug_tuple("CopyPngFile").field(r).field(d).finish()
            }
            OverlayResult::SaveAs(r, d) => f.debug_tuple("SaveAs").field(r).field(d).finish(),
            OverlayResult::Pin(r, d) => f.debug_tuple("Pin").field(r).field(d).finish(),
            OverlayResult::ColorCopied { colour, at } => f
                .debug_struct("ColorCopied")
                .field("text", &colour.value())
                .field("at", at)
                .finish(),
            // The recognised text is never logged: its length only.
            OverlayResult::TextCopied { text, at } => f
                .debug_struct("TextCopied")
                .field("chars", &text.chars().count())
                .field("at", at)
                .finish(),
            OverlayResult::Record(r) => f.debug_tuple("Record").field(r).finish(),
            OverlayResult::Cancelled => f.write_str("Cancelled"),
        }
    }
}

/// Why the overlay closed as cancelled when the user did not close it (an overlay must
/// never stay open unseen).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseReason {
    /// The session locked (`WTS_SESSION_LOCK`).
    SessionLocked,
    /// The session was disconnected (`WTS_CONSOLE_DISCONNECT`, `WTS_REMOTE_DISCONNECT`).
    SessionDisconnected,
    /// The PC is going to sleep (`PBT_APMSUSPEND`).
    Suspending,
    /// The display mode or the monitors changed (`WM_DISPLAYCHANGE`).
    DisplayChanged,
    /// The display turned off (`GUID_SESSION_DISPLAY_STATUS`).
    DisplayOff,
    /// The input desktop is no longer the user's: the lock screen, Ctrl+Alt+Del or a UAC
    /// prompt.
    DesktopSwitched,
    /// The overlay opened over a program without the focus, and another window is in front
    /// now: the overlay may be hidden, and its keys would be taken from that window.
    ForegroundChanged,
}

impl CloseReason {
    /// Something other than the user closed the overlay: what they drew is finished as Copy
    /// finishes it. Not when another window came in front, which the user brought there.
    pub(crate) fn finishes_drawing(self) -> bool {
        self != CloseReason::ForegroundChanged
    }

    /// For the log.
    pub(crate) fn describe(self) -> &'static str {
        match self {
            CloseReason::SessionLocked => "the session locked",
            CloseReason::SessionDisconnected => "the session was disconnected",
            CloseReason::Suspending => "the PC is going to sleep",
            CloseReason::DisplayChanged => "the display changed",
            CloseReason::DisplayOff => "the display turned off",
            CloseReason::DesktopSwitched => "the input desktop is not the user's",
            CloseReason::ForegroundChanged => "another window came in front",
        }
    }
}

/// Whether the overlay takes the keyboard focus when it opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Activation {
    /// It becomes the foreground window, as Snipping Tool's does: the keys reach it as
    /// window messages.
    Focused,
    /// It opens over a full-screen program without taking the focus or changing the
    /// foreground window, so the program is not minimised. Clicks and drags work without
    /// activating it; its keys come from the keyboard hook ([`Overlay::on_hook_key`]).
    Unfocused,
}

/// How far ahead the pointer is looked for a new highlight target ([`State::hover_latches`]):
/// up to the latched frame (one refresh, 4.2 ms at 240 Hz) and as far again for the
/// pointer's changes of speed; 1.4 refreshes at 144 Hz.
const HOVER_AHEAD: Duration = Duration::from_millis(10);

/// How long the watch leaves the foreground to the helper thread's switch before it looks
/// again itself: past it, a lost answer cannot keep the overlay from noticing.
const FOREGROUND_HELPER_WAIT: Duration = Duration::from_millis(500);

/// Bounded grace period for a cancelled in-flight game helper job whose worker has not yet
/// published its reply: past this bound, a stalled worker closes the game session with no
/// result rather than blocking the user indefinitely.
const CANCELLED_FOREGROUND_GRACE: Duration = Duration::from_millis(500);

/// Maximum age for a game pointer press + motion buffered while a game foreground helper job
/// is still in flight; older buffered input is discarded instead of replayed.
const PENDING_GAME_POINTER_MAX_AGE: Duration = FOREGROUND_HELPER_WAIT;

/// Upper bound on intermediate move coordinates retained in [`PendingGamePointer`].
const PENDING_GAME_POINTER_MAX_MOVES: usize = 64;

/// How many times the helper thread is asked to take the foreground for one focused show
/// before giving up (initial hand-off plus retries, all off the UI thread).
const FOREGROUND_HELPER_MAX_ATTEMPTS: u8 = 3;

/// What a pending helper foreground switch is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ForegroundPurpose {
    /// Initial focused open (`State::show`).
    Show,
    /// Cursor-trap breakout promotion from `Unfocused` to `Focused` (`State::promote_to_focused`).
    Promote,
}

/// Maximum bounded window during which a hide-time helper restore accepts a transient null
/// foreground (`GetForegroundWindow() == 0`) immediately after hiding a window Facet owned.
const RESTORE_ALLOW_NONE_WINDOW: Duration = Duration::from_millis(80);

/// The helper can finish after we close or reuse the windows. Keep the
/// original session and target until [`WM_OVERLAY_FOREGROUND`] arrives.
#[derive(Debug, Clone)]
struct ForegroundPending {
    /// Sent back as the message's `wparam`: an older show's answer is told apart.
    generation: usize,
    /// Session that queued this request, so replies from earlier sessions never mutate a
    /// newer session's state.
    session_id: u64,
    /// The window that takes the foreground.
    target: HWND,
    /// The program the overlay opened over, for the focus to go back to when the session
    /// ended before the answer came.
    shown_over: isize,
    /// When the switch was handed over.
    since: Instant,
    /// Attempt count (1 on the initial hand-off, up to [`FOREGROUND_HELPER_MAX_ATTEMPTS`]).
    attempts: u8,
    /// Whether this request came from an initial show or a cursor-trap promotion.
    purpose: ForegroundPurpose,
    /// Whether this acquisition is over a full-screen game (so the keyboard hook routes Esc
    /// until ownership arrives or the acquisition is cancelled).
    over_game: bool,
    /// Shared reply slot populated by the helper worker before posting `WM_OVERLAY_FOREGROUND`.
    reply: snip_win::ForegroundReplySlot,
}

/// A cancelled game helper foreground request whose `SetForegroundWindow` may already have
/// been in flight when the overlay downgraded, timed out, exited, or reused its HWND. Kept
/// until its reply arrives (or [`CANCELLED_FOREGROUND_GRACE`] elapses) so stray focus landed
/// on our window can be repaired and any worker foreign observation is never lost. Ordinary
/// desktop `Show` requests never enter this queue.
#[derive(Debug, Clone)]
struct CancelledForeground {
    generation: usize,
    session_id: u64,
    shown_over: isize,
    cancelled_at: Instant,
    reply: snip_win::ForegroundReplySlot,
}

/// An in-flight close-time game foreground restore queued on the helper thread, carrying
/// the shared reply slot so any foreign window observed by the worker permanently revokes
/// restore permission even before `WM_OVERLAY_RESTORE_DONE` is dispatched.
#[derive(Debug, Clone)]
struct PendingRestore {
    generation: usize,
    session_id: u64,
    target: isize,
    reply: snip_win::RestoreReplySlot,
}

/// Distinguishes direct `SetWindowPos` activation from a helper-thread handoff;
/// a fast handoff to the helper does not prove Windows has activated us yet.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ShowSteps {
    pub(crate) activated_in_show: bool,
    pub(crate) foreground_on_helper: bool,
}

/// The modifiers held with a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Mods {
    ctrl: bool,
    shift: bool,
    alt: bool,
}

const CLASS: PCWSTR = w!("snip-overlay");
// The entrance and exit timings are Snipping Tool's, measured at 240 Hz on 2026-11-22.
/// How long the dim takes to rise ([`snipping_dim`]).
const DIM_TIME: Duration = Duration::from_millis(snip_geometry::design::motion::DIM_IN_MS);
/// How long the dim takes to fade out when the overlay closes ([`snipping_dim`]).
const EXIT_TIME: Duration = Duration::from_millis(snip_geometry::design::motion::DIM_OUT_MS);
/// How long the dim fades out when the colour picker opens, and back in when it closes.
const PICKER_DIM_TIME: Duration = Duration::from_millis(snip_geometry::design::motion::FAST_MS);
/// Compositor-frame slack after [`PICKER_DIM_TIME`] before clearing the colour picker's
/// hidden dim bands, so DirectComposition finishes its final step before bands detach.
const PICKER_BAND_MARGIN: Duration = Duration::from_millis(20);
/// The timer that ends the compositor's fades ([`State::on_fade_timer`]).
const FADE_TIMER: usize = 0x534E_4644;
/// The mouse messages' flag for Shift held (`MK_SHIFT`): straight strokes, squares and
/// circles, read from the message, which needs no keyboard focus (over a full-screen game).
const MK_SHIFT: usize = 0x0004;
/// The timer that shows the tooltip of the control under the pointer once it has rested
/// there for Windows' hover time ([`snip_win::mouse_hover_time`]).
const TOOLTIP_TIMER: usize = 0x534E_5454;
/// The timer that takes the "Right-click to start over" hint away.
const HINT_TIMER: usize = 0x534E_4854;
/// The timer of the Text extractor's next step: what its scan found shows, or a message's
/// toast leaves ([`State::on_extract_timer`]).
const EXTRACT_TIMER: usize = 0x534E_5845;
/// The timer that shows the magnifier while selecting once the pointer rests
/// ([`State::on_loupe_timer`]).
const LOUPE_TIMER: usize = 0x534E_4C50;
/// How long that hint shows.
const HINT_SHOWS: Duration = Duration::from_secs(2);
/// A hint's text, its breadcrumb runs ([`snip_render::Tooltip::crumb`]), the monitor's
/// scale and the text's measured width in pixels.
type HintWidth = (String, Option<snip_render::Crumb>, u32, f32);
/// How far from a selection edge a handle can be grabbed, in DIPs.
pub(crate) const HANDLE_REACH_DIP: f32 = 8.0;
/// What the overlay raises while it is open: the process's and the UI thread's priorities
/// (with the thread's MMCSS task), and the device's GPU priority.
struct Boost {
    priority: PriorityBoost,
    /// The device's GPU priority before, put back on close.
    gpu_priority_before: Option<i32>,
    /// The GPU priority granted, for the log.
    gpu_priority: Option<i32>,
}

/// The GPU priority the overlay's device asks for while it is open: the top of
/// `IDXGIDevice::SetGPUThreadPriority`'s relative range (-7 to 7), which needs no
/// administrator rights (2026-11-22). Lower ones are tried if Windows refuses it.
const GPU_PRIORITY: i32 = 7;
/// The timer that checks, while the overlay is open, that it can still be seen and used
/// ([`watch_step`]).
const WATCH_TIMER: usize = 0x534E_5754;
/// How often that check runs.
const WATCH_EVERY_MS: u32 = 250;
/// The timer of the dismissal of a shell surface the overlay opened under
/// ([`State::on_shell_timer`]).
const SHELL_TIMER: usize = 0x534E_5348;
/// Posted to the first window by the capture worker: a monitor's pointer-free picture came
/// in ([`Frozen::notify_clean`]).
const WM_OVERLAY_CLEAN: u32 = WM_APP + 0x43;
/// Posted to the first window by the scan for windows that hide themselves from screenshots
/// ([`State::scan_hidden`]): its result is in.
const WM_OVERLAY_HIDDEN: u32 = WM_APP + 0x44;
/// Posted to the first window after Frame 1 so bar shadow/backdrop warm-up and deferred
/// magnetic window-rect collection run off the hotkey-to-overlay critical path.
const WM_OVERLAY_PREPARE_BARS: u32 = WM_APP + 0x46;
/// The helper posts this to the focus window after publishing its reply.
/// [`State::on_foreground_done`] can therefore run before the message arrives.
const WM_OVERLAY_FOREGROUND: u32 = WM_APP + 0x48;
/// Posted to the first window by the foreground helper thread when a close-time restore
/// finishes ([`State::on_restore_done`]): `wParam` is the restore generation, `lParam != 0`
/// when foreground reached `shown_over`.
// 0x52 belongs to the test overlay's read-only questions. Its handler
// runs first, so sharing that number would swallow every restore reply.
const WM_OVERLAY_RESTORE_DONE: u32 = WM_APP + 0x53;
#[cfg(feature = "test-hooks")]
const _: () = assert!(WM_OVERLAY_RESTORE_DONE != snip_win::overlay_probe::MESSAGE);
/// Posted to the first window by the hidden-window scan worker: the banner-click hook for
/// another program's notification banner is in ([`State::take_banner`]).
const WM_OVERLAY_BANNER: u32 = WM_APP + 0x4A;
/// Posted by the banner-click hook ([`snip_win::BannerClick`]): a main-button press on the
/// notification banner, which the banner never got; its point in `lParam`.
const WM_OVERLAY_FED_DOWN: u32 = WM_APP + 0x4B;
/// Its release, wherever it landed; its point in `lParam`.
const WM_OVERLAY_FED_UP: u32 = WM_APP + 0x4C;
/// The pointer moved over the banner during that press ([`snip_win::BannerClick::take_move`]).
const WM_OVERLAY_FED_MOVE: u32 = WM_APP + 0x4D;
/// What the banner-click hook posts.
const BANNER_FEED: snip_win::FeedMessages = snip_win::FeedMessages {
    down: WM_OVERLAY_FED_DOWN,
    up: WM_OVERLAY_FED_UP,
    moved: WM_OVERLAY_FED_MOVE,
};
/// Posted by the wheel hook of an overlay open without the focus ([`snip_win::WheelSink`]):
/// a turn of the wheel, which the program in front never got; laid out as `WM_MOUSEWHEEL`
/// (the delta in the high word of `wParam`; no key flags, Ctrl is read here).
const WM_OVERLAY_WHEEL: u32 = WM_APP + 0x4E;
/// The same for the horizontal wheel (`WM_MOUSEHWHEEL`), which the overlay does not use.
const WM_OVERLAY_HWHEEL: u32 = WM_APP + 0x4F;
/// What the wheel hook posts.
const WHEEL_FEED: snip_win::WheelMessages = snip_win::WheelMessages {
    vertical: WM_OVERLAY_WHEEL,
    horizontal: WM_OVERLAY_HWHEEL,
};

/// The overlay: hidden windows kept ready, shown over a frozen screen.
///
/// Use it on one thread, the one that runs its message loop. After each dispatched message,
/// [`Overlay::take_result`] tells whether the overlay closed.
///
/// While something moves, the loop also waits on [`Overlay::frame_waits`] and calls
/// [`Overlay::on_frame`] when one signals: each animation frame is painted when the window's
/// display can show it, and input is handled in between, never queued behind frames.
pub struct Overlay {
    state: Rc<RefCell<State>>,
}

/// A window's marks layer: its swap chain, and what it last presented.
struct Layer {
    target: Target,
    /// What the frame its swap chain last presented shows, so the next frame paints and
    /// presents only what changed; `None` when unknown (the next frame is painted whole).
    presented: Option<Footprint>,
    /// The [`frame_key`] of what that frame shows, to tell cheaply, before anything is
    /// made or a frame signal is taken, that nothing changed.
    shown_key: Option<u64>,
}

struct Window {
    hwnd: HWND,
    monitor: Monitor,
    /// The bottom layer: the frozen picture, undimmed, painted when the overlay shows and
    /// when the pointer-free picture replaces it.
    picture: Target,
    /// The picture's last frame shows the image of this session.
    picture_shown: bool,
    /// Only this monitor-local part needs replacing on the next picture paint.
    picture_part: Option<Rect>,
    /// How many times the picture layer was painted, for tests.
    picture_paints: u32,
    /// The top layer ([`paint_marks`]): the selection's marks, the labels and the bars,
    /// repainted where they change.
    marks: Layer,
    /// How the layers are composed, with the dim between them: four bands the compositor
    /// draws around the selection's hole ([`dim_bands`]), whose opacity it fades in and out
    /// by itself (at opacity `k` the screen shows `dim_for_theme(dark)·k` at the centre).
    stack: Layers,
    /// The frozen picture of this monitor while the overlay is open.
    image: Option<Image>,
    /// The bars' blurred backdrops and shadows over `image`, kept between frames.
    backdrop: Backdrop,
    /// What this window shows is not final: something was moving when it was last painted,
    /// or the overlay changed since. It gets animation frames until it is final.
    stale: bool,
    /// Whether the next frame for this window needs the `marks` swap chain (bar/selection
    /// animation, deferred marks paint, or pending unveil). When false, only DirectComposition
    /// layers (zone line flight / light cover) are moving, so `push_frame_waits` paces on the
    /// compositor clock and never stalls behind `marks`'s swap-chain waitable handle.
    marks_waiting: bool,
    skip_redraw: bool,
    /// When the compositor's fade of the dim (the entrance's, or the exit's) started on this
    /// window; `None` while none runs.
    fade: Option<Instant>,
    /// The zone line, the line over the window or zone the pointer lights: its one drawer,
    /// on the highlight layer, changed only through [`Window::put_line`] (and at the exit
    /// and the hide).
    line: line::HighlightLine,
    /// The rectangle selection line (cutout shadow, dark halo, dashed white border, corner
    /// brackets and side handles) on DirectComposition (`Layers::selection`), updated in the
    /// same commit as the dim bands so outline and dim never split by a frame.
    selection_line: selection_line::SelectionOutline,
    /// Quick markup drawings and Scan text highlights on DirectComposition (`Layers::underlay`,
    /// strictly below the dim bands and `SelectionLine`), allocated lazily only when used.
    underlay: underlay::OverlayUnderlay,
    /// The overlay's hint / zones breadcrumb layer on DirectComposition (`Layers::hint`),
    /// animated in and out natively without painting into the 4K `marks` swap chain.
    hint: hint::OverlayHint,
    /// Keep marks invisible until a frame of this capture is presented on the shown
    /// window and finishes on the GPU. The layer may hold an earlier capture's last
    /// frame, and frames presented while hidden never show. Reveal the marks and
    /// start the dim entrance in the same commit.
    veiled: bool,
    /// While `veiled`: the waits for the graphics card to finish the frame that brings the
    /// marks made so far, which ran out ([`paint::UNVEIL_TRIES`]), and how long they took.
    unveil_tries: u32,
    unveil_waited: Duration,
    /// The loop's wait took this window's frame signal and no frame was presented since:
    /// the display can take a frame now, though the signal is gone.
    signal_taken: bool,
    /// The late-latched frame of a Window-mode hover this window waits to paint
    /// ([`late_latch`]): its frame signal was taken, and moves only mark it stale until the
    /// latch timer fires.
    latch: Option<Latch>,
    /// Non-blocking late pointer check for the current compositor refresh: after an early
    /// compositor-clock commit (or idle watch tick) near an edge, wakes at
    /// [`HOVER_LATCH_MARGIN`] before the compositor's next frame and re-commits only if the
    /// pointer crossed into a new hover target.
    hover_check: Option<Instant>,
    /// The refresh rate of this window's monitor (`None` inside when Windows cannot say),
    /// looked up at its first late latch; `None` until then.
    refresh_hz: Option<Option<f64>>,
    /// What took this window's frame signal since the marks layer last presented, and
    /// when; `None` when nothing did. For the log of highlight changes that wait.
    took: Option<(Taker, Instant)>,
    /// When the marks layer last presented.
    presented_at: Option<Instant>,
    /// When `underlay` last painted and committed during a frame-driven markup drag without a
    /// matching `marks` present, so 1-8 kHz mouse moves coalesce until the compositor clock's
    /// next refresh instead of flooding `BeginDraw`/`Commit`.
    underlay_paced_at: Option<Instant>,
    /// When a pass during a frame-driven drag last found this window, its frame signal
    /// already taken, with nothing to show (no present, no commit): until the compositor
    /// clock's next frame (or a refresh later), further moves with the pointer on another
    /// monitor leave it to that frame instead of working out its frame again, so an idle
    /// second monitor costs one look a refresh, not one a move.
    idle_paced_at: Option<Instant>,
    /// Deadline until which an unfocused game output holds subsequent presents after a
    /// non-unveil `SyncInterval = 0` present so an immediate DXGI `frame_waitable` re-signal
    /// or early pointer move cannot present again inside the same nominal refresh. Kept across
    /// clean signals until it expires or a non-immediate present replaces it.
    immediate_cooldown_until: Option<Instant>,
    /// A highlight change waits for this window's next frame signal.
    deferred: Option<Deferral>,
    /// When the loop's wait last returned this window's frame signal (the wait's return,
    /// before the messages of that turn), for the breakdown of a drag's late frames.
    signal_seen: Option<Instant>,
    /// The pixels Quick markup's drawing changed since the marks layer last presented
    /// (virtual-desktop coordinates): the next frame repaints them.
    drawing_dirty: Vec<Rect>,
    /// The display's refreshes, from the marks layer's statistics after each frame of a
    /// drag ([`vblank_guard`]).
    vblank: VblankClock,
    /// While the frame trace is on ([`frame_trace`]): `signal_seen` in
    /// `QueryPerformanceCounter` ticks, and what the vblank guard did with that signal.
    signal_qpc: Option<i64>,
    guard_look: Option<GuardLook>,
    /// Visual tree properties changed (`set_dim`/`set_marks`) and still need a compositor
    /// commit; coalesced with the next `paint_windows` commit so `State::show` commits once
    /// before showing instead of twice.
    commit_pending: bool,
    /// Last bounds applied to `hwnd` so subsequent `SetWindowPos` calls pass
    /// `SWP_NOMOVE | SWP_NOSIZE` when the window's geometry has not changed.
    placed: Option<Rect>,
    /// A window one row tall over this one's bottom row, made ahead and hidden: shown at
    /// the hand-back, when this one is made a row shorter, it shows that row as before
    /// ([`snip_render::Layers::make_strip`]). `None` when it could not be made.
    strip: Option<HWND>,
    /// The strip is shown.
    strip_shown: bool,
}

/// The tooltip of the control under the pointer: which it is, and whether it shows.
#[derive(Debug, Clone, Default)]
struct Tip {
    /// The control the pointer rests on, whose tooltip shows after the hover time.
    over: Option<TipTarget>,
    /// The tooltip shown.
    shown: Option<Tooltip>,
    /// A press or a key hid it: it shows again only once the pointer has left the control.
    blocked: bool,
    /// The bar (or chip) a tooltip showed on, while the pointer stays over it: another
    /// control's there shows at once, without the hover time, as WinUI's do.
    warm: Option<Rect>,
}
// The magnetic edges' fades, pulse and flight: the motion table's ([`magnet_motion`]).
use magnet_motion::{FADE_S, Flight, SNAP_PULSE_MS};

struct Session {
    /// The frozen screen, until it goes to the caller with the result.
    frozen: Option<Frozen>,
    /// Where the mouse pointer was at the freeze, only for screenshots including it.
    screenshot_pointer: Option<Point>,
    selection: Selection,
    bar: Bar,
    /// Quick markup: the drawing, its tools, the toolbar and its flyout.
    markup: Markup,
    /// The overlay's active interaction mode (Snip, Record, Extractor, or Picker), mutually
    /// exclusive by construction.
    mode: SessionMode,
    /// The colour picker's smooth dim fade (`from -> 0.0` on open, `from -> 1.0` on close).
    /// Stored separately from [`SessionMode::Picker`] because the fade-back continues after
    /// closing the picker returns to [`SessionMode::Snip`].
    picker_dim: Option<PickerDim>,
    picker_leaving: Option<Box<crate::picker::MagnifierFade>>,
    /// The tooltip of the control under the pointer.
    tip: Tip,
    /// The access keys' tips, while Alt shows them.
    access: AccessKeys,
    /// The lens while selecting: it grows out of its pixel and back, and zooms
    /// ([`snip_render::LensMotion`]).
    lens: LensMotion,
    /// Opt-in magnetic edge snapping state (lazy pixels, speed/nudge gate, guides).
    magnetic: MagneticState,
    /// Rectangle mode's zone hover ([`zones`]).
    zones: ZoneHover,
    zone_log: zone_log::ZoneLog,
    /// Whether the pointer is slow enough for it ([`loupe::Pace`]), and when it rests.
    loupe_pace: loupe::Pace,
    /// Ctrl, as the lens reads it.
    ctrl: loupe::CtrlHold,
    /// Until when an arrow key's nudge keeps the lens ([`loupe::NUDGE_LINGER`]).
    nudged_until: Option<Instant>,
    /// The pointer's last position, where the lens shows before the press.
    lens_pointer: Option<Point>,
    /// The corner keyboard selection's last arrow moved, where the lens shows.
    keyboard_corner: loupe::KeyCorner,
    /// When [`LOUPE_TIMER`] is set for, while it is.
    lens_timer: Option<Instant>,
    /// Parts of a wheel notch turned with Ctrl, not yet a zoom step.
    wheel_part: i32,
    /// The hint about Ctrl showed in this capture ([`loupe::CTRL_HINT`]).
    ctrl_hint_shown: bool,
    /// The size label shows: it fades aside where the lens would cover it ([`TIP`]).
    label_shown: Presence,
    /// "Right-click to start over" beside the pointer, until it goes.
    hint: Option<(Tooltip, Instant)>,
    /// A hint whose time is up, while it fades out ([`BarAnimations::hint_opacity`]).
    hint_leaving: Option<Tooltip>,
    /// The zones breadcrumb's glide with the zone line's flight ([`hint::CrumbGlide`]).
    crumb_glide: Option<hint::CrumbGlide>,
    /// The hint shown asks for a right-click to start over: the
    /// next right-click does, while it shows; it goes with the hint.
    armed: bool,
    /// Since when a held-back press's hint waits for its first frame, for the log.
    feedback_at: Option<Instant>,
    /// The selection and markup a right-click started over from, while Ctrl+Z can still
    /// bring them back: until anything else is done.
    start_over: Option<StartedOver>,
    /// Scan text on this selection.
    scan: Scan,
    /// The Text extractor's glow, what its scan found, its words shown.
    extraction: Extraction,
    /// A message's toast beside its bar, while it shows.
    toast: Option<extractor::ShownToast>,
    /// The copy button confirming a copy in place (the picker's value, a QR chip's Copy):
    /// its check instead of a toast.
    copied: CopiedCheck,
    /// Only this session's latest text, QR code or colour can be confirmed.
    copying_text: Option<PendingText<scan::Confirmation>>,
    /// The lasting message under the capture bar, while it shows.
    notice: Option<extractor::Notice>,
    /// Another program's window over a monitor hides itself from screenshots, as the scan
    /// at the open found ([`State::take_hidden`]): the notice says so while the overlay
    /// shows.
    hidden: Option<extractor::NoticeSays>,
    /// That scan's result, until it comes in ([`WM_OVERLAY_HIDDEN`]).
    hidden_scan: Option<mpsc::Receiver<Option<snip_win::HiddenWindow>>>,
    /// True once `scan_hidden` finished across all monitors and found no display-affinity
    /// window, so `App::on_read` can skip its redundant UI-thread confirm scan.
    hidden_scan_clear: bool,
    /// A small copy gets one nonblocking poll before the last Windows calls of the exit.
    copy_exit_pending: bool,
    /// One small rectangle under a stationary drag, valid only for this frozen screen.
    drag_read: Option<DragRead>,
    /// The banner-click hook, until it comes in ([`WM_OVERLAY_BANNER`]).
    banner_rx: Option<mpsc::Receiver<snip_win::BannerClick>>,
    /// The banner-click hook, while a notification banner showed at the open; dropped with
    /// the session, which removes it.
    banner_click: Option<snip_win::BannerClick>,
    /// The wheel hook, while the session is open without the focus
    /// ([`State::sync_wheel_sink`]): the wheel comes here, not to the program in front.
    wheel_sink: Option<snip_win::WheelSink>,
    /// The press under way was taken from the notification banner: Windows does not know
    /// the button is down, so the overlay's own move messages say it is up
    /// ([`State::fed_pressing`]).
    fed_press: bool,
    /// A menu or a flyout was open at the last frame ([`State::messages_give_way`]).
    popup_open: bool,
    /// Windows' hover time when the overlay opened: tooltips show after it.
    hover_time: Duration,
    /// The capture bar's or the Quick markup toolbar's button with the keyboard focus (Tab;
    /// their ids differ).
    focus: Option<ControlId>,
    /// The open flyout's item with the keyboard focus ([`toolbar_keys`]).
    flyout_focus: Option<ControlId>,
    press: Option<Press>,
    /// During a markup drag ([`Markup::drags`]): where its last move went, so a frame's
    /// catch-up adds nothing when the pointer has not moved since.
    markup_at: Option<Point>,
    /// While the pen or the highlighter draws: the pointer's path taken so far.
    ink: Option<InkTrail>,
    /// The window on the bar's monitor, whose frames `pacing` counts.
    bar_window: usize,
    /// The frames painted during the entrance's fade, then the exit's (only those input or
    /// the bars' own animations ask for: the compositor fades the dim by itself); `None`
    /// once logged.
    pacing: Option<FadeFrames>,
    /// The frames of the drag of the selection under way, logged when it ends.
    drag: Option<DragFrames>,
    /// The frame trace of this session's frames, while it is on ([`frame_trace`]).
    trace: Option<FrameTrace>,
    /// Window mode, and Rectangle mode's zones: the frames that showed a new highlight (the
    /// window or zone under the pointer changed, no button held), with what each cost;
    /// logged when the overlay closes.
    highlight: DragFrames,
    /// The same frames: whether each presented while its move was handled, and how long
    /// after the move.
    highlight_timing: HighlightTiming,
    /// How many of those were painted whole (the change covered most of the monitor).
    highlight_whole: u32,
    /// Frames of the highlight's flight held for the hover's late latch
    /// ([`State::hover_latches`]); logged with the highlight's frames.
    hover_latched: u32,
    /// What the highlight the last frame showed lit ([`Selection::hover_rect`]); `None`
    /// before the first frame.
    highlight_shown: Option<Option<Rect>>,
    #[cfg(feature = "test-hooks")]
    copy_ignored: bool,
    stage: Stage,
    /// Windows' current "Animation effects" setting.
    animations: bool,
    /// The bar's, its menu's and the buttons' animations.
    motion: BarAnimations,
    /// The selection's marks in motion: the line over a window flying after its hole, the
    /// handles growing, what goes fading. Hit-testing and the capture never read them.
    marks_motion: SelectionAnimations,
    /// One-refresh display scanout lead applied when sampling [`Session::marks_motion`] so
    /// the first presented frame after a Window-mode hover switch already moves visibly.
    marks_lead: Duration,
    /// One compositor refresh of the bar's monitor (clamped to 2..=16.67 ms): used as a
    /// one-refresh head start for the key-opened picker bar and magnifier so Frame 1 shows
    /// their first visible step instead of a blank 0%-opacity frame.
    frame_period: Duration,
    /// Timestamp passed to `bar_enter_from` on the key-opened picker's first visible paint.
    #[cfg(test)]
    first_bar_paint_at: Option<Instant>,
    /// Last display timestamp painted for [`Session::marks_motion`], keeping sub-refresh
    /// retargets strictly continuous with what was just presented, and the frame turn
    /// ([`State::frame_turns`]) it was painted in ([`paint::marks_times`]).
    last_marks_at: Option<(Instant, u64)>,
    /// The open flyout's rows, swatches and switch knobs blending into their looks.
    flyout_looks: FlyoutLooks,
    dark: bool,
    accent: [u8; 4],
    /// Windows' "Transparency effects": the bars are acrylic when on.
    transparency: bool,
    /// How the overlay takes its keys; a focused one that never got the focus, or lost it
    /// to a full-screen program, changes to [`Activation::Unfocused`] ([`watch_step`]).
    activation: Activation,
    /// Without the focus: the foreground window the overlay is open over.
    shown_over: isize,
    /// One of the overlay's windows has been the foreground window.
    had_focus: bool,
    /// The process's and the UI thread's priorities, raised while the overlay is open.
    _priority: PriorityBoost,
    /// The device's GPU priority before the overlay raised it, put back on close.
    gpu_priority_before: Option<i32>,
    /// The dismissal of a shell surface (Start, Search...) the overlay opened under
    /// ([`State::on_shell_timer`]).
    shell: ShellCheck,
    /// Temporary suppression of Windows' client-area animations while a shell surface closes.
    shell_anim: Option<ShellAnimHold>,
    /// True while overlay windows stay hidden waiting for shortcut modifiers to release over
    /// a shell surface (avoids live Acrylic double-compositing over the frozen picture).
    windows_hidden: bool,
    /// Trigger handling and the start of the modifier wait, for deferred opening.
    deferred_times: Option<(Instant, Instant)>,
    /// True when post-show work (`prepare_bars`, `start_slow_pointer`, `scan_hidden`) was
    /// deferred alongside `windows_hidden` so `Esc` can go immediately after `SetWindowPos`.
    post_show_pending: bool,
    /// After that dismissal brought the overlay in front, while the shell hands the
    /// foreground back; ended by [`shell::HANDOVER_GRACE`] or the user's first press or key.
    handover: Option<Handover>,
    /// While opened [`Activation::Unfocused`]: detects a foreground game trapping the cursor
    /// at the screen's centre so the overlay can break out and take focus.
    cursor_trap: Option<cursor_trap::CursorTrap>,
    /// Last virtual-desktop pointer position seen on this session, used as a fallback if a
    /// press ends without `WM_LBUTTONUP` (`WM_CAPTURECHANGED` / `WM_CANCELMODE`).
    last_pointer: Option<Point>,
    /// The selection opened without windows. On a switch to Window mode it
    /// follows the provider's frozen list, or takes a snapshot if unavailable.
    windows_deferred: bool,
    /// The answer of Window mode's look at what frameless popups show, while it runs
    /// ([`Overlay::hug_later`]).
    hug: Option<std::sync::mpsc::Receiver<hug::PopupLook>>,
    /// Separate zones inside a Window-mode shell card union (Start and phone).
    card_trees: Vec<(u64, snip_geometry::ZoneTree)>,
    captured_parts: Retained,
    /// Hands the frozen picture to that look while shell band windows wait for it
    /// ([`State::poll_cards`]).
    card_picture: Option<std::sync::mpsc::Sender<Arc<LumaGrid>>>,
    /// `Some(monitor)` when the overlay opened over a full-screen app/game while recording
    /// game mode is enabled (with the app's monitor rect if known); `None` otherwise. Used
    /// to mark recordings started over that monitor with `quiet_game = true`.
    full_screen_app: Option<Option<Rect>>,
    /// `Some(monitor)` whenever the overlay opened over a full-screen game, independent of
    /// `[recording] game_mode`, so foreground safety and per-output VRR pacing never depend
    /// on a recording preference.
    full_screen_game: Option<Option<Rect>>,
    /// `(foreground_hwnd, is_full_screen_app)` observed when this session opened, so
    /// subsequent checks on the same foreground window reuse the result without repeating
    /// `SHQueryUserNotificationState` / cursor / clip queries.
    open_full_screen_app: (isize, bool),
    /// True once this session is bound to a full-screen game (either at open or after
    /// Start/shell dismissed back to a game): all promotions, repairs, and exit restores
    /// for `shown_over` must use the guarded helper thread, never synchronous UI-thread
    /// `SetForegroundWindow`.
    restore_over_game: bool,
    /// True when the open-time check reported a full-screen game with an unverifiable (`0` or
    /// Facet) HWND: stays guarded under the game state machine so it never adopts another app
    /// or runs refusal actions.
    game_check_unverified: bool,
    /// Monotonic identifier unique to this overlay session, matching helper replies to the
    /// exact session that queued them.
    session_id: u64,
    /// Once the user switches away or opens Save As, even a late reply
    /// must leave focus with the new window for the rest of this session.
    restore_allowed: bool,
    /// The compositor's clock boosted while the session lasts ([`State::boost_clock`]).
    clock_boost: Option<snip_render::ClockBoost>,
}

/// The overlay's active interaction mode. Mutually exclusive by construction so
/// conflicting cross-mode states (such as Record + Extractor, Picker + Extractor,
/// or Quick mark-up active inside Extractor or Record) are unrepresentable.
enum SessionMode {
    /// Screenshot capture, with optional Quick mark-up and/or combined capture mode
    /// (`[screenshots] unified_overlay`), which keeps a standing selection with its
    /// toolbar even when Quick mark-up is off.
    Snip {
        quick_markup: bool,
        unified_overlay: bool,
    },
    /// Video recording side: Start bar (or instant-record on selection when
    /// `instant_record` is true in combined capture mode). Never allows Photo ink,
    /// Quick mark-up, Text extractor, or Colour picker. Keeps `saved_quick_markup`
    /// so switching Video -> Photo restores the user's toggle.
    Record {
        instant_record: bool,
        saved_quick_markup: bool,
    },
    /// Text extractor: rectangle only, no Quick mark-up, no recording.
    /// `return_to_snip` is `Some` when entered from the Snip capture bar (for Back
    /// and Esc), `None` when opened directly via Win+Shift+T.
    Extractor {
        options: ExtractorOptions,
        return_to_snip: Option<Box<extractor::ReturnToSnip>>,
    },
    /// Colour picker replacing the capture bar: undims the screen and hides the
    /// selection and markup. Keeps the Snip flags so closing restores `Snip`.
    Picker {
        picker: Box<Picker>,
        quick_markup: bool,
        unified_overlay: bool,
    },
}

/// The overlay fading out after it closed: the session's frozen picture under a dim that
/// fades, nothing else, until the windows hide. Input during it is not handled.
struct Exit {
    session: Session,
    /// The dim's opacity when the overlay closed, which the fade starts from.
    from: f32,
    /// Held until this deadline (Text extractor's glow, or the recording hand-off waiting for
    /// `facet-video.exe` to paint its border and countdown) before the dim fade starts.
    held: Option<Instant>,
    /// Earliest moment [`State::release_record_hold`] may start the dim fade, so leaving
    /// bars finish their 83 ms glide without popping mid-flight.
    min_hold: Option<Instant>,
    /// True when `held` is waiting on the recording helper's hand-off rather than the Text
    /// extractor's glow.
    record_handoff: bool,
    /// While held: the capture bar fading out ([`snip_render::QUICK_LEAVE`]).
    leaving: Option<(std::sync::Arc<Bar>, Instant)>,
    /// While held for a combined-mode recording hand-off: the standing mark-up toolbar
    /// morphing into the counting record bar's exact screen rectangle.
    record_morph: Option<RecordMorphExit>,
    /// While held for a recording hand-off: when the selection frame (outline, brackets and
    /// side pills) began fading out into the arriving accent recording border.
    marks_exit: Option<Instant>,
}

/// The standing mark-up toolbar morphing into the counting record bar during exit.
struct RecordMorphExit {
    from: std::sync::Arc<Bar>,
    to: std::sync::Arc<Bar>,
    state: snip_render::RecordBarState,
    since: Instant,
}

/// How the overlay closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Closing {
    /// The user closed it: Esc, Close, Discard, Alt+F4, a confirmed capture.
    User,
    /// Something else closed it ([`CloseReason`]).
    Forced(CloseReason),
    /// Painting failed, or the windows are made again.
    Broken,
}

/// What closed the overlay without a capture, when nothing outside it did (those are
/// [`CloseReason`]s): logged as `overlay closed without a capture` ([`State::cancel_by`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cancel {
    /// Esc; `hook`: from the keyboard hook (the overlay without the focus), not from the
    /// overlay's window.
    Escape { hook: bool },
    /// `WM_CLOSE`: Alt+F4, or another program closed the window.
    WmClose,
    /// The capture bar's Close button.
    CloseButton,
    /// The capture bar's Discard button.
    DiscardButton,
    /// The selection's outcome was a cancel.
    Selection,
    /// The overlay had the focus and another program took it.
    FocusLeft,
    /// A QR code's link opened in the browser.
    LinkOpened,
    /// Something broke: what.
    Broken(&'static str),
}

impl Cancel {
    /// For the log.
    fn describe(self) -> &'static str {
        match self {
            Cancel::Escape { hook: true } => "Esc from the keyboard hook",
            Cancel::Escape { hook: false } => "Esc in the overlay's window",
            Cancel::WmClose => "WM_CLOSE",
            Cancel::CloseButton => "the Close button",
            Cancel::DiscardButton => "the Discard button",
            Cancel::Selection => "the selection cancelled",
            Cancel::FocusLeft => "the focus went to another program",
            Cancel::LinkOpened => "a QR code's link opened",
            Cancel::Broken(what) => what,
        }
    }
}

struct State {
    /// Narrator: the overlay windows' UI Automation provider, idle until a client asks.
    uia: crate::uia::Uia,
    /// Core's renderer, shared with the editors: one device for all of snip's windows.
    renderer: Rc<Renderer>,
    /// The renderer's [`Renderer::generation`] the windows were made at: another one
    /// means their layers are on a lost device ([`Overlay::device`] makes them again).
    built_on: u64,
    /// The widths of hints' texts, measured once per text, breadcrumb runs and scale
    /// ([`State::hint_width`]).
    hint_widths: Vec<HintWidth>,
    /// Whether `TOOLTIP_TIMER` is currently armed on the first window, avoiding redundant
    /// `KillTimer` syscalls when wheel steps or pointer moves disarm an inactive timer.
    tip_timer_armed: Cell<bool>,
    layout: Layout,
    windows: Vec<Window>,
    session: Option<Session>,
    /// The fade after the session closed, while it runs.
    exit: Option<Exit>,
    result: ResultSlot,
    last_choices: Option<(Mode, bool)>,
    desktop_check: fn() -> bool,
    /// The foreground window, 0 for none ([`foreground_window`]; tests replace it).
    foreground: fn() -> isize,
    /// Whether a window belongs to snip's process ([`snip_win::on_top::of_this_process`]; tests
    /// replace it): the focus going to one does not cancel the overlay.
    owns_window: fn(isize) -> bool,
    /// Whether a full-screen program is in front, returning its exact verified non-zero
    /// foreground HWND (`Some(hwnd)`) or `None` ([`snip_win::full_screen_app_hwnd`]; tests
    /// replace it). The verdict and the checked HWND always travel together.
    full_screen_check: fn() -> Option<isize>,
    /// Takes the foreground for one of the overlay's windows ([`snip_win::take_foreground`];
    /// tests replace it so nothing touches the live desktop).
    take_foreground: fn(isize) -> bool,
    /// Restores foreground to the previous non-overlay window when closing or handing off
    /// ([`restore_foreground_window`]; tests replace it so nothing touches the live desktop).
    restore_foreground: fn(isize),
    /// Restores foreground to a full-screen game off the UI thread
    /// ([`snip_win::restore_foreground_on_helper`]; tests replace it).
    restore_foreground_on_helper: fn(snip_win::RestoreForegroundRequest) -> bool,
    /// Cancellation gate for queued helper restores (cancelled when a new overlay opens or
    /// windows are destroyed so an old restore can never steal focus from a new session).
    restore_gate: snip_win::ForegroundGate,
    /// Queries a monitor's nominal refresh rate (`late_latch::monitor_hz`; tests replace it
    /// to verify the lookup is shared and never duplicated).
    monitor_hz: fn(HWND) -> Option<f64>,
    /// Queries the compositor clock (`Layers::compositor_clock`; tests replace it so latch
    /// timing tests do not depend on the host display's refresh rate or wake phase).
    #[cfg(test)]
    compositor_clock: fn(&Layers) -> Option<CompositorClock>,
    /// Gives the foreground back to a window from a helper thread at a confirm, if it is
    /// still on one of the overlay's windows ([`hand_back::hand_back`]; tests replace it).
    hand_back: fn(isize, Vec<isize>, snip_win::RestoreRevoke),
    /// A confirm's fade waits for Core to deliver its result before the foreground is
    /// handed back ([`Overlay::hand_back_now`]).
    hand_back_due: bool,
    /// Releases any active cursor clip rectangle ([`release_cursor_clip`]; tests replace it).
    free_clip: fn(),
    /// Called whenever an open session's [`Activation`] changes (`Unfocused` <-> `Focused`),
    /// so Core can re-sync the keyboard hook's routing immediately. Must not re-enter the
    /// overlay.
    on_activation_change: Option<Box<dyn Fn(Activation)>>,
    /// How [`State::warm_up`] shows and hides a window ([`place_window`]; tests replace it,
    /// so that nothing shows).
    place: fn(HWND, Rect, SET_WINDOW_POS_FLAGS) -> bool,
    /// Whether a window is shown ([`window_shown`]; tests replace it, their windows never
    /// show): a frame it presents while hidden is never seen.
    shown_check: fn(HWND) -> bool,
    /// The time spent in presents since [`State::show`] last reset it, for `present_ms`.
    presenting: Duration,
    /// [`State::paint_hidden`] runs: only the picture layers that keep what is painted while
    /// hidden are painted (surfaces), and the dim's bands set; no marks.
    pictures_only: bool,
    /// Of `presenting`, the waits for the graphics card before the marks came, for
    /// `unveil_wait_ms`.
    unveil_wait: Duration,
    /// Waits for the graphics card to finish the frame that brings the marks, for at most
    /// [`paint::UNVEIL_WAIT`]: true when it has ([`frame_drawn`]; tests replace it).
    frame_drawn: fn(&mut Target) -> bool,
    /// Waits for the graphics card to finish `clear_marks()`'s transparent frame on exit
    /// ([`fade::clear_wait_gpu`]; tests replace it).
    clear_wait: fn(&mut Target) -> bool,
    /// Flushes DWM after `clear_marks()` presents a transparent frame
    /// ([`fade::dwm_flush_win32`]; tests replace it).
    dwm_flush: fn() -> bool,
    /// Skips vblank waits during synthetic-clock / state-machine tests (`Target::present_immediate`).
    #[cfg(test)]
    present_immediate: bool,
    /// Where the last show's time went ([`ShowSteps`]).
    show_steps: Option<ShowSteps>,
    /// The window with the keyboard focus on this thread (`GetFocus`; tests replace it).
    focus_now: fn() -> isize,
    /// Sets the keyboard focus on one of the overlay's windows (`SetFocus`; tests replace it).
    set_focus: fn(isize),
    /// Whether input (keys, buttons, moves, raw input) waits in this thread's queue (tests
    /// replace it).
    input_waiting: fn() -> bool,
    /// Sets the pointer's shape on this thread (`SetCursor`; tests replace it).
    apply_system_cursor: fn(HCURSOR),
    /// Hands a foreground switch to the helper thread
    /// ([`snip_win::take_foreground_on_helper`]; tests replace it).
    take_foreground_on_helper: fn(snip_win::ForegroundRequest) -> bool,
    /// Cancellation epoch shared with queued/retrying foreground helper jobs.
    foreground_gate: snip_win::ForegroundGate,
    /// The switch handed to the helper thread, until its answer comes.
    foreground_pending: Option<ForegroundPending>,
    /// Pointer press and subsequent motion retained while a verified game session's foreground
    /// helper job is in flight (replayed once verified clean; discarded on foreign/cancel/expiry).
    pending_game_pointer: Option<PendingGamePointer>,
    /// Cancelled game helper switches whose late reply may still arrive if
    /// `SetForegroundWindow` was already in flight, so stray focus landed on our window can be
    /// repaired. Ordinary desktop `Show` requests never enter this queue.
    cancelled_foreground: std::collections::VecDeque<CancelledForeground>,
    /// Counts the switches handed to the helper thread ([`ForegroundPending::generation`]).
    foreground_generation: usize,
    /// Highest take generation that confirmed live overlay foreground ownership; stale
    /// repairs from earlier generations are unconditionally dropped.
    confirmed_take_generation: usize,
    /// Session ID of the most recently started session (active or exiting).
    current_session_id: u64,
    /// Shared per-session permanent restore revocation handle passed to every helper Take and
    /// Restore job so any foreign observation on the worker thread permanently revokes restore
    /// permission (including any queued hide-time null allowance).
    session_restore_revoke: snip_win::RestoreRevoke,
    /// Counts close-time helper restores so [`State::on_restore_done`] matches the active
    /// exit's restore reply before clearing `shown_over`.
    restore_generation: usize,
    /// Pending close-time helper restore for the active exit (with its shared reply slot).
    exit_restore_pending: Option<PendingRestore>,
    /// Recycled Take reply slot reused across captures once prior workers drop their clone.
    reusable_take_reply: Option<snip_win::ForegroundReplySlot>,
    /// Recycled Restore reply slot reused across game exits once prior workers drop their clone.
    reusable_restore_reply: Option<snip_win::RestoreReplySlot>,
    /// Permanently revokes restore permission for the current/closing session once a confirmed
    /// foreign foreground switch is observed (reset only when a new `State::show` begins).
    restore_revoked: bool,
    /// The pointer shape the overlay last set, so a redraw that leaves it as it is skips
    /// asking Windows what is under the pointer.
    cursor_set: Cell<Option<Shape>>,
    /// The "shown" pointer log still to write, with the shape set then: written when the
    /// posted bars message runs (or at "settled" if it never did), not between the first
    /// frame and the first input it can take.
    shown_pointer: Option<Option<Shape>>,
    shown_pointer_ms: Option<f64>,
    /// True right after `WM_SETCURSOR` updated the cursor so the immediately following
    /// `WM_MOUSEMOVE`'s `redraw()` skips a duplicate `refresh_cursor()`.
    cursor_fresh: Cell<bool>,
    /// When the compositor's fades under way are over: [`FADE_TIMER`] ends them then.
    fade_end: Option<Instant>,
    /// The hidden windows raised at the capture key's prefix, each with the window that was
    /// above it, to put back if no capture follows ([`Overlay::raise_ahead`]).
    raised_ahead: Vec<(HWND, Option<HWND>)>,
    /// Laid out during a successful warm paint and consumed by the next show.
    prepared_bar: Option<prefix::PreparedBar>,
    /// The priorities taken at the capture key's prefix for the show that follows
    /// ([`Overlay::boost_ahead`]), given back if no capture follows.
    boost_ahead: Option<Boost>,
    /// How many layers have been painted: for tests, which count the frames a fade costs.
    paints: u64,
    /// Tests: the windows are never shown.
    test_mode: bool,
    /// Tests: Windows' "Animation effects" count as this.
    animations_override: Option<bool>,
    /// Where the pointer is now (GetCursorPos; tests replace it): a drag's frame follows
    /// it, which may be newer than the last move message.
    pointer_now: fn() -> Option<Point>,
    /// The window under a point (`WindowFromPoint`; tests replace it).
    window_at: fn(Point) -> HWND,
    /// Moves the real pointer (SetCursorPos, an arrow key's nudge; tests replace it).
    move_cursor: fn(Point),
    /// The pointer's positions up to one, newest first, into a buffer the stroke keeps
    /// ([`snip_win::move_history_into`]; tests replace it): ink takes every one, not only
    /// the move messages'.
    move_history: fn(MovePoint, &mut Vec<MovePoint>),
    /// Called on the copy thread once it has copied a scan's pixels out, in place of the
    /// message that wakes the loop ([`State::scan_wake`]); tests set it.
    scan_wake: Option<snip_win::Wake>,
    /// The time of the message being handled ([`snip_win::message_time`]; tests replace it).
    message_time: fn() -> u32,
    /// A window was left out of captures (`WDA_EXCLUDEFROMCAPTURE`) because a pointer-free
    /// picture of the screen under it was still being captured ([`State::await_clean`]).
    /// Never set back to `WDA_NONE`: such windows are retired once hidden
    /// and made again when Core is idle ([`Overlay::retired`]).
    capture_excluded: bool,
    /// The demo switch (`snip_win::demo_show_chrome`): the windows are never left out of
    /// captures, as where Windows refuses it, so a demo recording shows the overlay.
    /// Tests set it as they need.
    show_chrome: bool,
    /// [`State::hide`] retired the windows: Core has yet to hear it
    /// ([`Overlay::take_retired`]).
    retire_noted: bool,
    /// Late latching of hover springs.
    latch: Option<LatchTimer>,
    /// The lens's moments ([`State::lens_due`]: its dwells, Ctrl's hold, the zones' light
    /// under a settled pointer) as a high resolution timer the loop waits on beside the
    /// messages, so each comes on time and not up to a system tick (~15.6 ms) late as a
    /// `SetTimer` does. `None` (then [`LOUPE_TIMER`] does it) where Windows cannot make one.
    lens_clock: Option<LatchTimer>,
    /// While a pointer move is handled: when its handling began ([`State::on_move`]).
    move_at: Option<Instant>,
    /// While a pointer move is handled: it is a foreground game's snap-back of the pointer
    /// ([`cursor_trap::CursorTrap::snapped_back`]), no move of the hand, so no pace takes
    /// it.
    move_warped: bool,
    /// While a pointer move is handled: the compositor's clock caught it, not a message.
    move_by_clock: bool,
    /// Window mode with no button held: the pointer is read at each compositor frame while
    /// it moves ([`crate::pointer_watch`]); `None` while it rests.
    hover_watch: Option<PointerWatch>,
    /// During [`Overlay::on_frame_timed`]: how the loop's turn came, for the breakdown of
    /// a drag's late frames.
    turn: Option<FrameTurn>,
    /// The frame turns taken so far ([`State::on_frame`], the lens's clock aside): a frame
    /// painted for input in the same turn as the last one goes to the same compositor frame.
    frame_turns: u64,
    /// Quick markup's colours and widths as last used: the next overlay of this session
    /// starts with them.
    markup_style: Style,
    /// The tool last chosen, shared with the editors: each capture starts with the tool it
    /// gives. Core sets its own; until then, the overlay's.
    tools: ToolMemory,
    /// The colour picker's format as last chosen: the next picker of this session starts
    /// with it. TODO: observe whether Snipping Tool remembers it.
    picker_format: ColorFormat,
    /// The picker's "Copy on click" (the `picker_copy_on_click` setting, or the toggle).
    picker_copy_on_click: bool,
    /// The format "Copy on click" copies in (`picker_copy_format`).
    picker_copy_format: PickerCopyFormat,
    /// When the magnifier while selecting shows (`[screenshots] selection_magnifier`).
    selection_magnifier: MagnifierMode,
    /// Combined capture mode (`[screenshots] unified_overlay`): keeps the standing selection
    /// and toolbar (with Start recording) even when Quick mark-up is off.
    unified_overlay: bool,
    /// Whether selection edges snap magnetically to window and image borders
    /// (`[screenshots] magnetic_edges`). Off by default.
    magnetic_edges: bool,
    /// What a hover in Rectangle mode lights (`[screenshots] rectangle_zones`), for the next
    /// capture.
    rectangle_zones: RectangleZones,
    /// When a zone lights in Rectangle mode (`[screenshots] zones_light`), for the next
    /// capture.
    zones_light: ZonesLight,
    /// Pin to screen (`[screenshots] pins`), for the next capture: Quick markup's Pin
    /// button and Ctrl+T.
    pins: bool,
    /// Where the zones come from ([`zones`]); `None` until Core gives one, and in tests
    /// that bring none.
    zone_source: Option<Box<dyn ZoneProvider>>,
    /// How many times the hint about the wheel over zones has shown (`[screenshots]
    /// zones_hint_shown`).
    zones_hint_shown: u8,
    /// That count changed since Core last asked: its new value, for Core to write.
    zones_hint_changed: Option<u8>,
    /// The lens's zoom as last chosen with Ctrl+wheel: kept while Facet runs, not written.
    lens_zoom: LensZoom,
    /// How many times the hint about Ctrl has shown (`[screenshots]
    /// magnifier_hint_shown`).
    magnifier_hint_shown: u8,
    /// That count changed since Core last asked: its new value, for Core to write.
    magnifier_hint_changed: Option<u8>,
    /// Whether Ctrl is held now (`GetAsyncKeyState`: right with or without the focus;
    /// tests replace it).
    ctrl_now: fn() -> bool,
    /// Ctrl's lens slows the pointer (`[screenshots] magnifier_slow_pointer`).
    magnifier_slow_pointer: bool,
    /// The slow pointer: on or off, its position, the pointer's measured gain.
    slow: slow_pointer::SlowPointer,
    /// The clip the slow pointer set, released on every way out and on drop.
    clip: slow_pointer::Clip,
    /// Raw mouse input, read while a capture shows with the slow pointer allowed.
    raw_input: slow_pointer::RawInput,
    #[cfg(test)]
    raw_input_requested: slow_pointer::RawMode,
    #[cfg(test)]
    wheel_sink_requested: bool,
    /// The capture bar has the Snip and Record switch (`[recording] enabled`).
    video_available: bool,
    /// The next session opens on the Record side.
    video_next: bool,
    /// A Start on the Record side fades the overlay out: the recording counts down
    /// (`[recording] countdown`), so its first frame comes long after the fade. Without a
    /// countdown the overlay hides at once, so no frame of the recording holds its dim
    /// ([`fade::fades_out`]).
    record_fades: bool,
    /// Whether the most recent `OverlayResult::Record` was started from the dedicated Record
    /// Start bar (`true`) or from combined capture mode (`false`).
    record_from_start_bar: bool,
    /// Milliseconds `facet-video.exe` should wait before revealing its settled record bar
    /// while the overlay finishes morphing its standing mark-up toolbar into that exact rect.
    record_bar_reveal_delay_ms: u32,
    /// Whether the next session opens over a full-screen app/game while recording game mode
    /// is enabled (and its monitor rect if known), set by Core right before `show`.
    full_screen_next: Option<Option<Rect>>,
    /// Independent full-screen game detection for the next session (and its monitor rect if
    /// known), set by Core regardless of `[recording] game_mode`.
    full_screen_game_next: Option<Option<Rect>>,
    /// `(foreground_hwnd, is_full_screen_app)` already queried by `App::capture` before
    /// freezing, reused in [`State::show`] when the foreground window has not changed so
    /// ordinary desktop opens do not repeat the full-screen check.
    full_screen_open_next: Option<(isize, bool)>,
    /// The full-screen game's window the next session opens over without the focus, set by
    /// Core from [`snip_win::FullScreenCheck::foreground`] right before `show`: no zone
    /// lights over it ([`ZoneHover::over_game`]).
    zone_game_next: Option<u64>,
    zone_log_next: Option<zone_log::ZoneLog>,
    /// The next session opens straight in the colour picker ([`Overlay::show_picker`]).
    picker_next: bool,
    /// Whether the most recent `OverlayResult::Record` targets a full-screen game monitor
    /// and should omit topmost recording chrome (`RecordJob::quiet_game`).
    record_quiet_game: bool,
    /// Optional countdown override for the most recent `OverlayResult::Record` (`Some(false)`
    /// on instant full-monitor fallback when foreground is refused).
    record_countdown_override: Option<bool>,
    /// The key being handled came from the keyboard hook ([`Overlay::on_hook_key`]).
    key_from_hook: bool,
    /// What last closed the overlay without a capture, also when something outside did
    /// ([`State::cancel_by`], [`State::cancel`]); for the tests.
    cancelled_by: Option<&'static str>,
    /// The result is a capture the overlay finished as something else closed it
    /// ([`State::copy_drawing`]).
    closed_copy: bool,
    /// The format of the value last copied by hand from the picker's bar, HEX until then:
    /// `last` copies in it. Kept while snip runs.
    picker_last_copied: ColorFormat,
    /// The toggle changed on the picker's bar since Core last asked: its new state, for
    /// Core to write to the settings.
    copy_on_click_changed: Option<bool>,
    /// The Text extractor's switches from the settings (`[text] extractor_auto_copy`,
    /// `extractor_remove_line_breaks`), used when Text extractor is opened from the capture
    /// bar.
    extractor_options: ExtractorOptions,
    /// The keys the capture bar shows with its tools ([`Overlay::set_tool_keys`]).
    tool_keys: Arc<ToolKeys>,
    /// A Text extractor switch changed on its bar since Core last asked: both as they are
    /// now, for Core to write to the settings.
    extractor_changed: Option<ExtractorOptions>,
    /// The Start bar's sound switches: the system sound, the microphone
    /// (`[recording] system_sound`, `microphone`).
    record_sound: (bool, bool),
    /// The last click of each Start bar sound switch, for Core when the overlay ends.
    record_sound_changed: Option<snip_ipc::AudioChanges>,
    /// Queues a copy. Tests answer directly, without touching the clipboard.
    copy_text: CopyText,
    /// Hands a QR code's address to Windows (Open link, Send email, Call phone number);
    /// `false` when it could not. Tests replace it: nothing ever opens.
    open_address: fn(&str) -> bool,
    /// Shift was held with the last mouse message (`MK_SHIFT`).
    mouse_shift: bool,
    /// Ctrl state tracked from messages (`MK_CONTROL`, `WM_KEYDOWN`/`WM_KEYUP`, `WM_ACTIVATE`)
    /// when `selection_magnifier == MagnifierMode::Off` so magnetic snapping never polls
    /// `GetAsyncKeyState` per `WM_MOUSEMOVE`.
    mouse_ctrl: bool,
    /// Text recognition: off until Core turns it on from `[text] enabled`. One
    /// for the overlay's life, so a late result of an earlier capture never passes for a
    /// later one's.
    text: TextActions,
    /// Where recognition results go: Core's mailbox, from [`Overlay::set_text`].
    text_sink: Option<TextSink>,
    /// Tests: the pixels the last frame of a marks layer painted and presented.
    marks_px: u64,
    /// Cached Windows appearance settings populated during warm-up / first show and
    /// invalidated on `WM_SETTINGCHANGE`, `WM_DWMCOLORIZATIONCOLORCHANGED`, `WM_THEMECHANGED`,
    /// or `WM_POWERBROADCAST`, keeping WinRT `UISettings::new()` and registry reads off the
    /// hotkey → overlay show critical path.
    system_look: Option<SystemLook>,
    /// The contrast theme's generation this window last painted with
    /// ([`snip_render::contrast::heard`]).
    contrast_seen: u32,
    /// Snapshot of visible desktop windows for lazy Window-mode switches; tests replace it.
    snapshot_windows: fn() -> Vec<WindowInfo>,
    /// Whether the most recently closed session's background hidden-window scan finished clean.
    last_hidden_scan_clear: bool,
}

fn failed(context: &'static str) -> WinError {
    WinError::new(context, E_INVALIDARG.0)
}

pub(crate) fn win(context: &'static str) -> impl Fn(windows::core::Error) -> WinError {
    move |e| WinError::new(context, e.code().0)
}

impl State {
    /// Closes the overlay as cancelled for `reason`, if it is open, and logs why. The
    /// windows hide at once, also when they are fading out. A capture with something drawn
    /// on it is not lost: it is copied ([`State::copy_drawing`]).
    fn cancel(&mut self, reason: CloseReason) {
        self.pending_game_pointer = None;
        if self.copy_drawing(reason) {
            self.end_exit(false);
            return;
        }
        if reason == CloseReason::ForegroundChanged {
            self.revoke_all_restore();
        }
        if self.session.is_some() {
            info!(
                reason = reason.describe(),
                "overlay closed without a capture"
            );
            if let Some(s) = &mut self.session {
                s.zone_log.outcome = Some(reason.describe());
            }
            self.cancelled_by = Some(reason.describe());
            self.close_cancelled(Closing::Forced(reason));
        }
        self.end_exit(false);
    }

    /// Closes the overlay as cancelled by `why`, if it is open, and logs it: as the user
    /// closed it ([`State::finish_cancelled`]), or at once when something broke.
    fn cancel_by(&mut self, why: Cancel) {
        self.pending_game_pointer = None;
        if matches!(why, Cancel::FocusLeft) {
            self.revoke_all_restore();
        }
        if self.session.is_some() {
            info!(reason = why.describe(), "overlay closed without a capture");
            if let Some(s) = &mut self.session {
                s.zone_log.outcome = Some(match why {
                    Cancel::Escape { .. } => "esc",
                    Cancel::Broken(_) => "broken",
                    _ => why.describe(),
                });
            }
            self.cancelled_by = Some(why.describe());
        }
        match why {
            Cancel::Broken(_) => self.close_cancelled(Closing::Broken),
            _ => self.finish_cancelled(),
        }
    }

    /// Whether an ordinary desktop foreground switch is still waiting on its helper reply.
    fn desktop_foreground_pending(&self) -> bool {
        self.foreground_pending
            .as_ref()
            .is_some_and(|p| !p.over_game)
    }
}

/// The foreground window, 0 for none.
fn foreground_window() -> isize {
    // SAFETY: plain call.
    unsafe { GetForegroundWindow() }.0 as isize
}

#[cfg(test)]
mod tests;
