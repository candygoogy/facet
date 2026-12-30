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
use snip_text::QR_TEXT_COPIED;
use snip_win::{MovePoint, OverlayKey, PriorityBoost, WinError};

use tracing::{info, warn};
use windows::Win32::Foundation::{E_INVALIDARG, HANDLE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Direct3D11::ID3D11Device;
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::ValidateRect;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemServices::MK_CONTROL;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, ReleaseCapture, SetCapture, VK_CONTROL, VK_DELETE, VK_DOWN, VK_ESCAPE, VK_LCONTROL,
    VK_LEFT, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL, VK_RETURN, VK_RIGHT, VK_RMENU,
    VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ClipCursor, CreateWindowExW, DefWindowProcW, DestroyWindow, GWL_EXSTYLE, GWLP_USERDATA,
    GetCursorPos, GetForegroundWindow, GetQueueStatus, GetWindowLongPtrW, GetWindowThreadProcessId,
    HCURSOR, HTCLIENT, HWND_TOPMOST, IDC_ARROW, IDC_CROSS, IDC_IBEAM, IDC_SIZEALL, IDC_SIZENESW,
    IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, IsIconic, IsWindow, IsWindowVisible, KillTimer,
    LoadCursorW, MA_NOACTIVATE, PostMessageW, QS_INPUT, RegisterClassExW, SET_WINDOW_POS_FLAGS,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetCursor, SetForegroundWindow,
    SetTimer, SetWindowLongPtrW, SetWindowPos, WA_INACTIVE, WINDOW_STYLE, WM_ACTIVATE,
    WM_ACTIVATEAPP, WM_APP, WM_CANCELMODE, WM_CAPTURECHANGED, WM_CHAR, WM_CLOSE, WM_DISPLAYCHANGE,
    WM_DPICHANGED, WM_DWMCOLORIZATIONCOLORCHANGED, WM_ERASEBKGND, WM_GETOBJECT, WM_INPUT,
    WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN,
    WM_MOUSEACTIVATE, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCHITTEST, WM_PAINT,
    WM_POWERBROADCAST, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR, WM_SETTINGCHANGE, WM_SYSCHAR,
    WM_SYSCOLORCHANGE, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_THEMECHANGED, WM_TIMER, WNDCLASSEXW,
    WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WindowFromPoint,
};
use windows::core::{PCWSTR, w};

use crate::frame_pacing::{DragFrames, FadeFrames, HighlightTiming};
use crate::frame_trace::{self, FrameTrace, GuardLook};
use crate::late_latch::{self, LatchTimer, Plan};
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
    CopyText, MK_LBUTTON, PendingText, client_point, copy_text_then, ctrl_held, key_down,
    open_address_now,
};

mod cursor_trap;
mod extractor;
mod fade;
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
use access_keys::{AccessKeys, is_alt};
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

/// The frozen screen and, for a plain copy, the readback queued before the exit fade.
pub(crate) struct CaptureSource {
    pub parts: Retained,
    pub attempt: Option<u64>,
    pub frozen: Frozen,
    pub read: Option<Result<Readback, snip_capture::CaptureError>>,
}

impl From<Frozen> for CaptureSource {
    fn from(frozen: Frozen) -> Self {
        Self {
            parts: None,
            frozen,
            read: None,
            attempt: None,
        }
    }
}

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
    pub fn describe(self) -> &'static str {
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

// During the entrance, a pointer that moves as the overlay opens is followed on the
// compositor's clock from the show on ([`State::watch_from_show`]), not only after a first
// move message, whose turn of the loop handles the activation and the overlay's own posted
// work first; and that work (`WM_ACTIVATE`, the bars' warm-up, zones coming in) first
// paints a frame that waits
// ([`State::entrance_pointer_first`]). The user's real use of 2026-12-11: the first frame
// of such a pointer came 9 to 23 ms after the show, 3 to 4.7 ms of it in those messages;
// on the screen (`xtask smooth`, `entrance moving`, 2026-12-11) 3 of 3 runs without a late
// frame, against 2 of 3 before.

/// How far ahead the pointer is looked for a new highlight target ([`State::hover_latches`]):
/// up to the latched frame (one refresh, 4.2 ms at 240 Hz) and as far again for the
/// pointer's changes of speed; 1.4 refreshes at 144 Hz.
const HOVER_AHEAD: Duration = Duration::from_millis(10);

/// How a show places one window. Only the focused open's own window, when its first frame
/// is not early (a shell surface in front, a deferred show), is activated inside the show; every other window, and
/// that one when its frame is early, shows without activation, and
/// [`snip_win::take_foreground`] after the first frame does the switch. Activated in the
/// show, Windows mostly made the switch (and the program in front letting go) there, before
/// the early frame: the user's screen session of 2026-12-11 measured key to overlay p50
/// 6.0 / 7.1 ms this way against 7.2 / 8.1 ms activated in the show.
fn show_flags(focus: bool, early: bool) -> SET_WINDOW_POS_FLAGS {
    if focus && !early {
        SWP_SHOWWINDOW
    } else {
        SWP_SHOWWINDOW | SWP_NOACTIVATE
    }
}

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

/// Arms the shell-surface check on `target` (the foreground was refused: a shell surface,
/// Start or Search, may be up above the overlay); the timer's first tick looks, off the
/// first frame's path. False, and no check, when the timer cannot be set: the overlay stays
/// as before, its keys from the hook.
fn arm_shell_check(s: &mut Session, target: HWND) -> bool {
    s.shell = ShellCheck::Pending {
        target: target.0 as isize,
    };
    // SAFETY: our own window; no callback, so WM_TIMER is posted to it.
    if unsafe { SetTimer(Some(target), SHELL_TIMER, shell::DISMISS_EVERY_MS, None) } == 0 {
        s.shell = ShellCheck::Idle;
        false
    } else {
        true
    }
}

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

/// Live foreground classification returned by the single foreground guard
/// ([`State::bound_check_with`] / [`State::bound_check`]).
///
/// ## Scope split: Desktop (`20f6f5e`) vs Verified Full-Screen Game (fail-closed)
///
/// The fail-closed foreground state machine applies **only** to sessions bound to a verified
/// full-screen game (or opened under an unverified full-screen game check, plus cursor-trap
/// `Promote` jobs, editor opens over a game, and unified `Win+Shift+R` over a game):
/// - **Ordinary desktop sessions (`!Session::is_game_session()`)** follow the `20f6f5e`
///   (v0.3.0) foreground path: early-frame opens hand a single-shot switch to the helper pool
///   (falling back inline via `take_foreground` if refused or unavailable), never push desktop
///   jobs into `cancelled_foreground`, never block pointer input or commits on a helper job,
///   never time out into a stuck state, and make no extra `GetForegroundWindow` or
///   `owns_window` calls vs `20f6f5e`.
/// - **Verified full-screen game sessions (`Session::is_game_session()`)** run fail-closed:
///   1. No binding without a verified non-zero, non-Facet game HWND (`(0, true)` or any
///      unverifiable HWND is treated as unverified and never adopts another app).
///   2. Nothing commits while any same-session game job is unresolved; pointer presses and
///      motion just before publication are buffered for the same session until verified clean
///      and discarded on foreign switch, cancellation, fallback, or expiry.
///   3. All relevant game reply slots are verified ready BEFORE inspecting them
///      ([`State::verify_game_worker_slots`]), preventing publication races across slots.
///   4. Cancelled in-flight game jobs have a bounded grace period
///      ([`CANCELLED_FOREGROUND_GRACE`]), after which a stalled worker closes the session with
///      no result; late completions from older sessions are strictly fenced by `session_id`.
///   5. Any confirmed `Foreign` foreground (live UI or worker reply) cancels immediately and
///      revokes restore permission permanently; `allow_none_until` is granted ONLY at the
///      final post-hide check after proving `Facet { overlay: true }` pre-hide.
///   6. "Focused" (`had_focus = true`, `Activation::Focused`, and cursor-clip release) is
///      committed ONLY on confirmed `Facet { overlay: true }` ownership; otherwise hook Esc
///      routing stays active (and Esc always closes immediately).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BoundForeground {
    /// Verified, non-zero, non-Facet bound target HWND (`shown_over`).
    Game(isize),
    /// One of Facet's own windows (`overlay == true` when it is one of this overlay's
    /// windows; `false` for another Facet window such as a flyout, toast, or editor).
    Facet { hwnd: isize, overlay: bool },
    /// Confirmed foreign application window (non-zero, neither the bound window nor Facet).
    Foreign(isize),
    /// Null (`0`), transient/unverifiable foreground, or no verified bound window (`0`).
    Unknown,
}

/// Maximum bounded window during which a hide-time helper restore accepts a transient null
/// foreground (`GetForegroundWindow() == 0`) immediately after hiding a window Facet owned.
const RESTORE_ALLOW_NONE_WINDOW: Duration = Duration::from_millis(80);

/// Compile-time proof tokens for foreground-guarded operations.
///
/// Private fields inside this submodule ensure that ONLY the guard methods defined here can
/// mint a token; skipping the guard at any committing operation, refusal path, or ownership
/// confirmation is a compile error rather than a silent bypass.
mod fg_tokens {
    use super::{
        Activation, BoundForeground, CaptureSource, CloseReason, FOREGROUND_HELPER_MAX_ATTEMPTS,
        ForegroundPending, ForegroundPurpose, Frozen, OverlayResult, Rect, State,
        WorkerSlotsStatus,
    };

    /// Private storage for the overlay's committed outcome: non-`Cancelled` results can ONLY
    /// be written through [`ResultSlot::commit_result`] with a guard-minted [`CommitToken`].
    pub(super) struct ResultSlot {
        inner: Option<(OverlayResult, CaptureSource)>,
    }

    impl ResultSlot {
        pub(super) fn new() -> Self {
            Self { inner: None }
        }

        pub(super) fn take(&mut self) -> Option<(OverlayResult, CaptureSource)> {
            self.inner.take()
        }

        pub(super) fn commit_result(
            &mut self,
            result: OverlayResult,
            source: CaptureSource,
            _token: CommitToken,
        ) {
            debug_assert!(
                !matches!(result, OverlayResult::Cancelled),
                "commit_result is only for non-Cancelled results; use commit_cancelled"
            );
            self.inner = Some((result, source));
        }

        pub(super) fn commit_cancelled(&mut self, frozen: Frozen) {
            self.inner = Some((OverlayResult::Cancelled, frozen.into()));
        }
    }

    /// Proof that committing a non-`Cancelled` [`super::OverlayResult`] has passed the
    /// unified foreground guard (no completed foreign worker reply, no unresolved foreground
    /// helper job, and positive bound/overlay ownership when guarded).
    #[must_use]
    pub(in super::super) struct CommitToken {
        _priv: (),
    }

    /// Proof that a final `Promote` worker reply confirmed the bound game still owns the
    /// foreground with zero foreign or unknown observations, immediately revalidated by one
    /// fresh live UI foreground read. Required by [`State::finish_promote_refused`].
    #[must_use]
    pub(super) struct RefusalToken {
        _priv: (),
    }

    /// Private proof that [`State::begin_pre_show_check`] ran while no overlay session,
    /// exit fade, or unresolved foreground job was active. Never leaves `fg_tokens`.
    struct UnopenedProof {
        _priv: (),
    }

    impl UnopenedProof {
        fn into_commit_token(self) -> CommitToken {
            CommitToken { _priv: () }
        }
    }

    /// Foreground classification established before opening overlay windows in [`State::show`].
    /// Callers cannot construct an unopened commit proof from booleans; `unopened` is derived
    /// directly from actual open state inside [`State::begin_pre_show_check`] and consumed
    /// internally by [`State::commit_unopened_full_screen_record`].
    pub(super) struct PreShowCheck {
        unopened: Option<UnopenedProof>,
        pub(super) bound_foreground: isize,
        pub(super) over_game: bool,
        pub(super) game_check_unverified: bool,
        pub(super) full_screen_game: Option<Option<Rect>>,
        pub(super) full_screen_app: Option<Option<Rect>>,
        pub(super) cancelled_foreign: bool,
        pub(super) previous_foreground: isize,
    }

    impl RefusalToken {
        /// Converts a validated refusal proof into a [`CommitToken`] so the refusal action
        /// can commit its instant monitor Copy or quiet Record through the single result
        /// choke point.
        pub(super) fn into_commit_token(self) -> CommitToken {
            CommitToken { _priv: () }
        }
    }

    impl State {
        /// For a drawing finished because something other than the user closed the overlay
        /// ([`State::copy_drawing`]). The guard below keeps a key or click meant for
        /// another program from confirming a capture; here none confirms it. `None` for a
        /// reason that does not finish it.
        pub(in super::super) fn closed_commit_token(reason: CloseReason) -> Option<CommitToken> {
            reason
                .finishes_drawing()
                .then_some(CommitToken { _priv: () })
        }

        /// Single foreground guard for committing a capture result (`Copy`, `SaveAs`, `Pin`,
        /// `Record`, `ColorCopied`, `TextCopied`).
        ///
        /// 1. On ordinary desktop sessions (`!needs_bound_guard()`), mints immediately with
        ///    zero worker polls and zero extra `GetForegroundWindow` calls (matching `20f6f5e`):
        ///    desktop captures never block commits on a helper job.
        /// 2. On game-bound or unverified-game sessions, verifies ALL relevant game worker
        ///    slots are ready FIRST and then inspects every reply
        ///    ([`State::verify_game_worker_slots`]), refusing while any game job is unresolved
        ///    and cancelling on any foreign observation or stalled-worker expiry.
        /// 3. Runs live [`State::bound_check`]: `Foreign` cancels immediately, `Unknown` never
        ///    mints.
        pub(in super::super) fn guard_commit_result(&mut self) -> Option<CommitToken> {
            if !self.needs_bound_guard() {
                return self.session.is_some().then_some(CommitToken { _priv: () });
            }
            match self.verify_game_worker_slots() {
                WorkerSlotsStatus::Cancelled => return None,
                WorkerSlotsStatus::Unresolved => {
                    if self.session.is_some()
                        && matches!(self.bound_check(), BoundForeground::Foreign(_))
                    {
                        self.cancel_foreign_loss();
                    }
                    return None;
                }
                WorkerSlotsStatus::CleanAndReady => {}
            }
            let unfocused = self
                .session
                .as_ref()
                .map(|s| s.activation == Activation::Unfocused)?;
            match self.bound_check() {
                BoundForeground::Game(_) | BoundForeground::Facet { overlay: true, .. } => {
                    Some(CommitToken { _priv: () })
                }
                BoundForeground::Facet { overlay: false, .. } if !unfocused => {
                    Some(CommitToken { _priv: () })
                }
                BoundForeground::Foreign(_) => {
                    self.cancel_foreign_loss();
                    None
                }
                BoundForeground::Unknown | BoundForeground::Facet { overlay: false, .. } => None,
            }
        }

        /// Classifies the live foreground window at the start of [`State::show`] before
        /// opening overlay windows, capturing an internal [`UnopenedProof`] strictly from
        /// actual runtime open state (`session.is_none() && exit.is_none()`).
        ///
        /// Structural rules preserved:
        /// - No binding without a verified non-zero, non-Facet game HWND.
        /// - Compare HWNDs FIRST on desktop opens (`Some((checked_fg, false))`) so stable
        ///   desktop opens make zero extra `owns_window` or `full_screen_check` calls.
        /// - Verdict and HWND travel together: bind EXACTLY the HWND returned by
        ///   `full_screen_check`.
        pub(super) fn begin_pre_show_check(
            &mut self,
            full_screen_open: Option<(isize, bool)>,
            full_screen_game: Option<Option<Rect>>,
            full_screen_app: Option<Option<Rect>>,
        ) -> PreShowCheck {
            let unopened = (self.session.is_none() && self.exit.is_none())
                .then_some(UnopenedProof { _priv: () });
            let previous_foreground = (self.foreground)();
            let mut cancelled_foreign = false;
            let (
                bound_foreground,
                over_game,
                game_check_unverified,
                full_screen_game,
                full_screen_app,
            ) = match full_screen_open {
                Some((checked_fg, true)) => {
                    if checked_fg == 0 || self.is_app_hwnd(checked_fg) {
                        (0, false, true, None, None)
                    } else if matches!(
                        self.bound_check_with(checked_fg, previous_foreground),
                        BoundForeground::Foreign(_)
                    ) {
                        cancelled_foreign = true;
                        (checked_fg, true, false, full_screen_game, full_screen_app)
                    } else {
                        (checked_fg, true, false, full_screen_game, full_screen_app)
                    }
                }
                Some((checked_fg, false)) => {
                    if checked_fg != 0 && checked_fg == previous_foreground {
                        (previous_foreground, false, false, None, None)
                    } else if let Some(fs_hwnd) =
                        (self.full_screen_check)().filter(|&h| h != 0 && !self.is_app_hwnd(h))
                    {
                        (fs_hwnd, true, false, full_screen_game, full_screen_app)
                    } else {
                        (previous_foreground, false, false, None, None)
                    }
                }
                None => {
                    if let Some(fs_hwnd) =
                        (self.full_screen_check)().filter(|&h| h != 0 && !self.is_app_hwnd(h))
                    {
                        (fs_hwnd, true, false, full_screen_game, full_screen_app)
                    } else if (full_screen_game.is_some() || full_screen_app.is_some())
                        && previous_foreground != 0
                        && !self.is_app_hwnd(previous_foreground)
                    {
                        (
                            previous_foreground,
                            true,
                            false,
                            full_screen_game,
                            full_screen_app,
                        )
                    } else {
                        let had_unverified_game =
                            full_screen_game.is_some() || full_screen_app.is_some();
                        (
                            if had_unverified_game {
                                0
                            } else {
                                previous_foreground
                            },
                            false,
                            had_unverified_game,
                            None,
                            None,
                        )
                    }
                }
            };
            PreShowCheck {
                unopened,
                bound_foreground,
                over_game,
                game_check_unverified,
                full_screen_game,
                full_screen_app,
                cancelled_foreign,
                previous_foreground,
            }
        }

        /// Commits an unopened unified `Win+Shift+R` (`Mode::FullScreen`) recording internally
        /// before any overlay session opens.
        ///
        /// Never returns or exposes a [`CommitToken`]. Requires both the [`UnopenedProof`]
        /// derived from actual open state in [`State::begin_pre_show_check`] AND live
        /// `self.session.is_none() && self.exit.is_none()`.
        /// Over a full-screen game (or unverified game check), requires a fresh live foreground
        /// read positively confirming `BoundForeground::Game(bound_hwnd)`.
        pub(super) fn commit_unopened_full_screen_record(
            &mut self,
            pre_show: PreShowCheck,
            selection: crate::record_flow::RecordSelection,
            frozen: Frozen,
        ) -> Result<(), Frozen> {
            let Some(proof) = pre_show.unopened else {
                return Err(frozen);
            };
            if pre_show.cancelled_foreign
                || self.session.is_some()
                || self.exit.is_some()
                || pre_show.game_check_unverified
            {
                return Err(frozen);
            }
            if pre_show.over_game {
                let live_fg = (self.foreground)();
                match self.bound_check_with(pre_show.bound_foreground, live_fg) {
                    BoundForeground::Game(h)
                        if h == pre_show.bound_foreground && pre_show.bound_foreground != 0 => {}
                    BoundForeground::Foreign(_) => {
                        self.revoke_all_restore();
                        return Err(frozen);
                    }
                    _ => return Err(frozen),
                }
            } else if pre_show.full_screen_game.is_some() || pre_show.full_screen_app.is_some() {
                return Err(frozen);
            }
            let token = proof.into_commit_token();
            self.record_from_start_bar = false;
            self.record_bar_reveal_delay_ms = 0;
            self.record_quiet_game =
                super::record::selection_is_quiet_game(&selection, pre_show.full_screen_app);
            self.record_countdown_override = None;
            self.result
                .commit_result(OverlayResult::Record(selection), frozen.into(), token);
            Ok(())
        }

        /// Validates that a final `Promote` helper reply authorizes the refusal action:
        /// - must be the final attempt of a `Promote` job for the active session with no
        ///   other job in flight;
        /// - no foreign observation or restore revocation may have occurred in this session;
        /// - the worker MUST have published a non-empty observation log where EVERY observed
        ///   HWND classifies as `BoundForeground::Game(pending.shown_over)` (no foreign
        ///   window, no null/unknown ambiguity, and foreground never left the game);
        /// - immediately revalidated on the UI thread with one fresh foreground read.
        ///
        /// Any doubt returns `None` (no refusal action).
        pub(super) fn validate_final_worker_refusal(
            &mut self,
            pending: &ForegroundPending,
            worker_reply: Option<&snip_win::ForegroundReply>,
        ) -> Option<RefusalToken> {
            if self.verify_game_worker_slots() != WorkerSlotsStatus::CleanAndReady {
                return None;
            }
            if pending.purpose != ForegroundPurpose::Promote
                || pending.attempts < FOREGROUND_HELPER_MAX_ATTEMPTS
                || self.restore_revoked
                || self.session_restore_revoke.is_revoked()
                || pending.shown_over == 0
                || !self.session.as_ref().is_some_and(|s| {
                    s.session_id == pending.session_id && s.shown_over == pending.shown_over
                })
            {
                return None;
            }
            let reply = worker_reply?;
            if reply.set || reply.observed.is_empty() {
                return None;
            }
            for &obs in &reply.observed {
                match self.bound_check_with(pending.shown_over, obs) {
                    BoundForeground::Game(h) if h == pending.shown_over => {}
                    BoundForeground::Foreign(_) => {
                        self.cancel_foreign_loss();
                        return None;
                    }
                    _ => return None,
                }
            }
            match self.bound_check() {
                BoundForeground::Game(h) if h == pending.shown_over => {
                    Some(RefusalToken { _priv: () })
                }
                BoundForeground::Foreign(_) => {
                    self.cancel_foreign_loss();
                    None
                }
                _ => None,
            }
        }
    }
}

use fg_tokens::{CommitToken, RefusalToken, ResultSlot};

/// A foreground switch handed to the helper thread ([`State::foreground_on_helper`]),
/// until its [`WM_OVERLAY_FOREGROUND`] comes back.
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

/// Outcome of checking all relevant game helper worker slots in strict order (readiness
/// first, observation inspection second) so no slot can publish a foreign reply between
/// inspection and readiness checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WorkerSlotsStatus {
    /// Every relevant same-session game slot is ready, all inspected replies are clean, and
    /// `session_restore_revoke` is not tripped.
    CleanAndReady,
    /// At least one relevant game job is still unresolved (within grace); any already-ready
    /// foreign reply has still been checked and cancelled if present.
    Unresolved,
    /// A foreign observation or a cancelled game job stalled past [`CANCELLED_FOREGROUND_GRACE`]
    /// cancelled/revoked the session.
    Cancelled,
}

/// Pointer press and subsequent motion retained while a verified game session's foreground
/// helper job is still in flight (before reply publication). Replayed ONLY once the same
/// session's reply is verified clean; discarded immediately on foreign switch, cancellation,
/// focus fallback, capture loss, or expiry ([`PENDING_GAME_POINTER_MAX_AGE`]).
struct PendingGamePointer {
    session_id: u64,
    since: Instant,
    down: Point,
    shift: bool,
    moves: Vec<Point>,
    up: Option<Point>,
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
    over_game: bool,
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

/// What [`Overlay::warm_up`] did, for the log.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WarmedUp {
    /// The queries a show makes (theme, accent, transparency, priorities), ms.
    pub queries_ms: f64,
}

/// Where one show of the overlay spent its time, from [`State::show`]'s start to its end,
/// in ms: for the log line "overlay: shown, step by step".
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct ShowSteps {
    /// The pictures, the session and the first frame painted while hidden.
    pub(crate) setup_ms: f64,
    /// Showing the windows (`SetWindowPos`).
    pub(crate) show_windows_ms: f64,
    /// Taking the foreground and the focus ([`snip_win::take_foreground`]). After an early
    /// frame only handing it to the helper thread ([`State::foreground_on_helper`]); the
    /// switch itself is logged as "overlay: foreground taken on the helper thread".
    pub(crate) take_foreground_ms: f64,
    /// Painting the first visible frame (with the selection placed at the pointer), its
    /// presents left out.
    pub(crate) paint_ms: f64,
    /// The first visible frame's presents.
    pub(crate) present_ms: f64,
    /// Of `present_ms`, the wait for the graphics card before the marks come
    /// ([`Window::veiled`]).
    pub(crate) unveil_wait_ms: f64,
    /// That wait ran out (or failed): the marks are still held back, and wait for the
    /// frame on the next turns ("overlay: the marks came late").
    pub(crate) unveil_pending: bool,
    /// Of `paint_ms`, the parts of the frame that brings the marks ([`FirstParts`]).
    pub(crate) parts: FirstParts,
    /// After it: the pointer's shape set, and the bars made ahead ([`State::prepare_bars`]).
    pub(crate) bars_ms: f64,
    /// From the show's start to the first visible frame presented.
    pub(crate) first_frame_ms: f64,
    /// That frame was painted before the foreground switch: a focused open with no shell
    /// surface in front paints it right after the windows show, then takes the foreground
    /// ([`snip_win::take_foreground`], which waits for the program in front to let go).
    pub(crate) first_frame_early: bool,
    /// Windows activated the focus window inside the show's `SetWindowPos`: it was in front
    /// when the switch began. Read so, not from `take_foreground_ms`, which is short too
    /// when the switch only goes to the helper thread.
    pub(crate) activated_in_show: bool,
    /// The switch went to the helper thread ([`State::foreground_on_helper`]).
    pub(crate) foreground_on_helper: bool,
    /// The whole show.
    pub(crate) total_ms: f64,
}

/// Where the first visible frame's paint (`paint_ms`, presents left out) goes, on the
/// screen split between the entrance's start, the marks' frame and the commit that unveils
/// them: which call meets the wait of about 1 ms for the graphics card or the compositor
/// that lands in `paint_ms` or in `unveil_wait_ms` from one open to the next. In ms.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct FirstParts {
    /// The entrance begun ([`State::begin_entrance`]), when the frame comes early.
    pub(crate) entrance_ms: f64,
    /// The marks' target made ready to paint into ([`Target::begin`]).
    pub(crate) begin_ms: f64,
    /// The marks drawn.
    pub(crate) draw_ms: f64,
    /// Their drawing ended ([`snip_render::Painter::finish`]).
    pub(crate) finish_ms: f64,
    /// The commit that brings them, with the dim's entrance.
    pub(crate) commit_ms: f64,
    /// The selection told where the pointer is ([`State::first_outcome`]).
    pub(crate) outcome_ms: f64,
    /// From the paint's start to the marks' target made ready: the frame's state worked out.
    pub(crate) prepare_ms: f64,
    /// The mark of their drawing's end left on the graphics card ([`Target::mark_drawn`]).
    pub(crate) mark_ms: f64,
    /// From their present's return to the commit, the wait for the card left out: the
    /// dim's bands, the marks' opacity and the dim's fade set.
    pub(crate) layers_ms: f64,
    /// Of `layers_ms`, the dim's fade set ([`snip_render::Layers::fade_dim_begun`], which
    /// asks the compositor for its frame statistics).
    pub(crate) fade_ms: f64,
    /// From the commit to the paint's end.
    pub(crate) tail_ms: f64,
}

impl FirstParts {
    /// Adds `d` to the part `part` picks.
    fn add(&mut self, part: fn(&mut FirstParts) -> &mut f64, d: Duration) {
        *part(self) += d.as_secs_f64() * 1000.0;
    }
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
/// Scan text's toast once text is copied: the QR chip's words for every text copy, so it tells from a capture's.
const TEXT_COPIED: &str = QR_TEXT_COPIED;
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
/// Posted to the focus window by the foreground helper thread
/// ([`State::foreground_on_helper`]): the switch is done ([`State::on_foreground_done`]).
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

/// Looks for another program's notification banner and, when one shows, starts the
/// banner-click hook for the overlay's window `hwnd`, which goes to the overlay through `tx`
/// and [`WM_OVERLAY_BANNER`]. A closed overlay dropped the receiver: the hook goes at once.
fn arm_banner_click(hwnd: isize, tx: &mpsc::Sender<snip_win::BannerClick>) {
    let started = Instant::now();
    let found = snip_win::find_banner();
    let find_us = started.elapsed().as_secs_f64() * 1e6;
    let Some(banner) = found else {
        info!(
            find_us = format!("{find_us:.1}"),
            "overlay: no notification banner on screen"
        );
        return;
    };
    info!(
        class = banner.class,
        exe = banner.exe.as_str(),
        pid = banner.pid,
        left = banner.rect.left,
        top = banner.rect.top,
        width = banner.rect.width(),
        height = banner.rect.height(),
        find_us = format!("{find_us:.1}"),
        "overlay: a notification banner is on screen"
    );
    match snip_win::BannerClick::install(&banner, hwnd, BANNER_FEED) {
        Ok(click) => {
            if tx.send(click).is_ok() {
                // SAFETY: posting to a window of this process is allowed from any thread; to
                // a window destroyed since, the call fails harmlessly.
                let _ = unsafe {
                    PostMessageW(
                        Some(HWND(hwnd as *mut core::ffi::c_void)),
                        WM_OVERLAY_BANNER,
                        WPARAM(0),
                        LPARAM(0),
                    )
                };
            }
        }
        Err(e) => warn!("overlay: the notification banner keeps its clicks: {e}"),
    }
}

/// Job sent to the persistent background hidden-window scanner thread.
struct HiddenScanJob {
    monitors: Vec<Rect>,
    hwnd: isize,
    /// Where the scan's result goes; `None`: no scan (the Text extractor).
    tx: Option<mpsc::Sender<Option<snip_win::HiddenWindow>>>,
    /// Where the banner-click hook goes, if one is wanted ([`arm_banner_click`]); looked
    /// for first, as it takes well under a millisecond.
    banner: Option<mpsc::Sender<snip_win::BannerClick>>,
}

/// Returns a persistent lazy worker thread for `scan_hidden`, avoiding a per-open OS thread
/// spawn while keeping zero idle threads until an overlay actually opens.
fn hidden_scan_worker() -> Option<&'static mpsc::Sender<HiddenScanJob>> {
    static WORKER: OnceLock<Option<mpsc::Sender<HiddenScanJob>>> = OnceLock::new();
    WORKER
        .get_or_init(|| {
            let (tx, rx) = mpsc::channel::<HiddenScanJob>();
            let spawned = std::thread::Builder::new()
                .name("hidden-window scan".into())
                .spawn(move || {
                    while let Ok(job) = rx.recv() {
                        if let Some(banner) = &job.banner {
                            arm_banner_click(job.hwnd, banner);
                        }
                        let Some(tx) = job.tx else { continue };
                        let started = Instant::now();
                        let found = snip_win::hidden_window_over_any(&job.monitors);
                        info!(
                            ms = snip_capture::ms(started.elapsed()),
                            found = found.is_some(),
                            "overlay: scanned for windows that hide themselves"
                        );
                        // A closed overlay dropped the receiver: nothing to tell.
                        if tx.send(found).is_ok() {
                            // SAFETY: posting to a window of this process is allowed from any
                            // thread; to a window destroyed since, the call fails harmlessly.
                            let _ = unsafe {
                                PostMessageW(
                                    Some(HWND(job.hwnd as *mut core::ffi::c_void)),
                                    WM_OVERLAY_HIDDEN,
                                    WPARAM(0),
                                    LPARAM(0),
                                )
                            };
                        }
                    }
                });
            match spawned {
                Ok(_) => Some(tx),
                Err(e) => {
                    warn!("overlay: cannot start hidden-window scan worker: {e}");
                    None
                }
            }
        })
        .as_ref()
}

/// Whether handling `msg` may change what UI Automation sees of the overlay (its bars,
/// the focus, the selection), so the provider's model syncs after it. Not after a
/// `WM_GETOBJECT` (it syncs as it answers), nor after high-frequency or paint messages that
/// never rebuild the element tree (`WM_INPUT`, `WM_SETCURSOR`, `WM_MOUSEMOVE`, `WM_TIMER`,
/// `WM_PAINT`, `WM_NCHITTEST`). Drag-size notifications and Window-mode highlight focus on
/// `WM_MOUSEMOVE` run through [`State::sync_uia_move`] without rebuilding the tree per packet.
fn uia_may_change(msg: u32) -> bool {
    !matches!(
        msg,
        WM_GETOBJECT
            | WM_INPUT
            | WM_SETCURSOR
            | WM_MOUSEMOVE
            | WM_OVERLAY_FED_MOVE
            | WM_TIMER
            | WM_PAINT
            | WM_NCHITTEST
    )
}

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
    /// The marks are held at 0 until a frame is presented while the window is shown: its
    /// layer may still hold an earlier capture's last frame, and a frame presented while
    /// the window is hidden is never shown (flip model).
    /// Holds the marks layer at 0 opacity until a frame of this capture's is presented on the
    /// shown window and finished on the GPU, then unveils it atomically with the dim entrance.
    veiled: bool,
    /// True only after `clear_marks()` presented a transparent `[0, 0, 0, 0]` frame, waited
    /// for the GPU to finish it, and flushed DWM before hiding. When true, Frame 1 still
    /// keeps `marks` at opacity 0 until `Present(0, 0)` submits it, then unveils immediately
    /// without spinning in `wait_for_drawn` because the previous front buffer is transparent.
    marks_clean: bool,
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

/// Why a window's frame is currently held in [`Window::latch`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LatchKind {
    /// Window-mode hover spring late latching.
    Hover,
    /// One-period cooldown after an unfocused game `SyncInterval = 0` present.
    Cooldown,
}

/// A late-latched or cooldown-held frame waiting for its time.
#[derive(Debug, Clone, Copy)]
struct Latch {
    /// When it is painted: its margin before the compositor's next frame, or the cooldown end.
    at: Instant,
    /// Its time came (the latch timer fired): the window's next frame is this one.
    due: bool,
    /// Whether this hold belongs to hover late-latching or immediate-present cooldown.
    kind: LatchKind,
}

/// Conservative late-latch margin for Window-mode hover spring animations: hover frames paint
/// in ~0.30 ms (7x headroom), so waking 2.0 ms before the compositor's next refresh cuts fast
/// window-sweep response latency by ~1.5-2.0 ms without risking missed refreshes.
const HOVER_LATCH_MARGIN: Duration = Duration::from_millis(2);

/// Late latching of active Window-mode hover springs ([`HOVER_LATCH_MARGIN`]): its
/// high-resolution waitable timer.
struct LateLatch {
    timer: Option<LatchTimer>,
}

impl LateLatch {
    fn new() -> LateLatch {
        LateLatch {
            timer: LatchTimer::new(),
        }
    }
}

impl Window {
    /// The target whose frame signal paces this window: the marks layer, which every
    /// change of what the window shows presents a frame of (the picture is painted only
    /// when the overlay shows, without waiting).
    fn pacer(&self) -> &Target {
        &self.marks.target
    }

    /// What the layers show is unknown (the window was hidden, or the picture
    /// changed): the next frame paints both whole. The zone line's template does not depend
    /// on the frozen picture and stays warm across captures until [`Overlay::trim_idle`].
    fn forget_frames(&mut self) {
        self.picture_shown = false;
        self.picture_part = None;
        self.marks.presented = None;
        self.marks.shown_key = None;
        self.drawing_dirty.clear();
        self.underlay.forget();
        self.underlay_paced_at = None;
        self.idle_paced_at = None;
        self.hint.forget();
        self.immediate_cooldown_until = None;
    }

    /// Cached nominal refresh rate for this window's monitor (queried once per display mode
    /// via `lookup`, shared across entrance lead, late latching, and VRR vblank pacing).
    pub(super) fn refresh_hz(&mut self, lookup: fn(HWND) -> Option<f64>) -> Option<f64> {
        let hwnd = self.hwnd;
        *self.refresh_hz.get_or_insert_with(|| lookup(hwnd))
    }

    /// Populates [`Window::vblank`]'s nominal period from the shared [`Window::refresh_hz`]
    /// cache if not already set, avoiding duplicate `EnumDisplaySettingsW` lookups.
    pub(super) fn ensure_vblank_rate(&mut self, freq: i64, lookup: fn(HWND) -> Option<f64>) {
        if self.vblank.needs_rate() {
            let hz = self.refresh_hz(lookup);
            self.vblank.set_rate(hz, freq);
        }
    }

    /// What the marks layer shows is unknown: its next frame paints it whole.
    fn forget_marks(&mut self) {
        // The zone line and selection line are painted again too (a theme's change), where
        // they are.
        self.line.forget();
        self.selection_line.forget();
        self.underlay.forget();
        self.hint.forget();
        self.marks.presented = None;
        self.marks.shown_key = None;
        self.drawing_dirty.clear();
    }
}

/// Whether a window presents a frame now ([`State::paint_windows`]), and why: for the log
/// of highlight changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Go {
    /// It waits for its next frame signal.
    Wait,
    /// The caller paints every window (the first frames).
    Always,
    /// It has shown no frame since it appeared.
    First,
    /// It is not paced.
    Unpaced,
    /// Its frame signal was taken with no frame since.
    Taken,
    /// Its frame signal was there.
    Ready,
    /// The signal was not there, but the display has shown the last frame presented.
    Shown,
}

impl Go {
    fn presents(self) -> bool {
        self != Go::Wait
    }

    /// For the log.
    fn name(self) -> &'static str {
        match self {
            Go::Wait => "wait",
            Go::Always => "always",
            Go::First => "first",
            Go::Unpaced => "unpaced",
            Go::Taken => "taken",
            Go::Ready => "ready",
            Go::Shown => "shown",
        }
    }
}

/// Which path took a window's frame signal: the loop's wait ([`State::on_frame`]), or a
/// zero-timeout look ([`Target::frame_ready`]) by input ([`State::redraw`]), an animation
/// frame or the exit's first frame. For the log of highlight changes that wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Taker {
    LoopWait,
    Input,
    Timer,
    Frame,
    Exit,
}

impl Taker {
    /// For the log.
    fn name(self) -> &'static str {
        match self {
            Taker::LoopWait => "loop_wait",
            Taker::Input => "input",
            Taker::Timer => "timer",
            Taker::Frame => "frame",
            Taker::Exit => "exit",
        }
    }
}

/// How a highlight change that waited for its window's frame signal is counted in the
/// log: by what had taken the signal since the window's last frame (`None`: nothing did,
/// the signal never came).
fn deferred_name(took: Option<Taker>) -> &'static str {
    match took {
        None => "deferred_signal_never_came",
        Some(Taker::LoopWait) => "deferred_taken_by_loop_wait",
        Some(Taker::Input) => "deferred_taken_by_input",
        Some(Taker::Timer) => "deferred_taken_by_timer",
        Some(Taker::Frame) => "deferred_taken_by_frame",
        Some(Taker::Exit) => "deferred_taken_by_exit",
    }
}

/// A highlight change waiting for a window's next frame signal ([`Window::deferred`]).
#[derive(Debug, Clone, Copy)]
struct Deferral {
    /// When the move that made it was handled.
    moved: Instant,
    /// What had taken the window's signal since its last frame, then.
    took: Option<Taker>,
    /// The move was caught by reading the pointer on the compositor's clock, not by a
    /// move message ([`State::hover_watch`]).
    by_clock: bool,
}

/// Whether the pointer, at the speed it has, may change the highlight's target `lit` (the
/// window or zone it lights, `None` for none) within [`HOVER_AHEAD`]: it may leave it. With
/// none lit any window it reaches is new. A smaller zone inside the lit one is not looked
/// for: its frame shows a refresh later, as without the latch.
fn target_may_change(lit: Option<Rect>, watch: &PointerWatch) -> bool {
    lit.is_none_or(|r| !r.contains(watch.ahead(HOVER_AHEAD)))
}

/// When a hover late latch or late pointer check should wake on `w` (`margin` before the
/// compositor's next frame `clock`). `None` when the compositor cannot say when its next
/// frame comes, when `w`'s monitor rate does not match the compositor's (e.g. a VRR rate
/// mismatch or another monitor's rate), or when [`late_latch::plan`] says to act now.
fn latch_at(
    w: &mut Window,
    clock: Option<CompositorClock>,
    margin: Duration,
    monitor_hz: fn(HWND) -> Option<f64>,
) -> Option<Instant> {
    let clock = clock?;
    let hz = w.refresh_hz(monitor_hz);
    if !hz.is_some_and(|hz| late_latch::rate_matches(hz, clock.period)) {
        return None;
    }
    let now = Instant::now();
    let target = late_latch::upcoming(clock.next, clock.period, now)?;
    match late_latch::plan(now, target, clock.period, margin) {
        Plan::Latch { at } => Some(at),
        Plan::Now => None,
    }
}

/// The late latch of a hover's frame on `w`, whose frame signal was just taken
/// ([`late_latch`]): painted `margin` before the compositor's next frame (`clock`, from the
/// window's DirectComposition device). `None`, and the frame is painted now as without late
/// latching, when [`latch_at`] returns `None`.
fn latch_window(
    w: &mut Window,
    clock: Option<CompositorClock>,
    margin: Duration,
    monitor_hz: fn(HWND) -> Option<f64>,
) -> Option<Latch> {
    latch_at(w, clock, margin, monitor_hz).map(|at| Latch {
        at,
        due: false,
        kind: LatchKind::Hover,
    })
}

/// Where the main button went down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Press {
    /// On the capture bar or its menu. Only the pressed control can act on release.
    Controls(Option<ControlId>),
    /// Quick markup's: the drawing tool, the toolbar or a flyout ([`Markup::route_pointer`]
    /// routes the rest of the drag).
    Markup,
    /// On the screen: the selection gets the drag.
    Selection,
    /// A press that only closed the menu.
    Swallowed,
    /// On a QR chip's button: it acts on release over the same button.
    Chip(ControlId),
}

/// Scan text on a session's selection. The words themselves are the
/// overlay's [`TextActions`]', which outlive the session.
#[derive(Default)]
struct Scan {
    /// The selection the words are read from: any change of it drops them.
    region: Option<Region>,
    /// The selection's pixels on their way to the recogniser.
    reading: Option<scan::ScanRead>,
    /// What the editor's scan keeps too: the picture's origin (the region's top-left), the
    /// words selected, the chip hovered, a Quick redact waiting.
    shared: ScanState,
    /// The chips of the QR codes found, one per code in the order found, on the screen,
    /// in a row by the toolbar ([`place_chips`]).
    chips: Vec<Chip>,
    /// Each chip's code, on the screen.
    codes: Vec<Rect>,
    /// Drawing and pen setting the current scan's chips were made for.
    chips_for: Option<(u64, bool)>,
    /// The chip under the pointer, by its place in `chips`: its code is outlined.
    chip_over: Option<usize>,
    /// The scan found words: a press outside the selection is held back, as after drawing.
    words: bool,
}

/// What a right-click started over from, while Ctrl+Z can still bring it back.
struct StartedOver {
    selection: Selection,
    markup: Markup,
    /// The words the selection's scan had found, and the scan: they come back with it.
    words: Option<(TextState, Scan)>,
}

impl Scan {
    /// A new scan's: nothing read or found yet; the highlights repaint.
    fn cleared(&self) -> Scan {
        Scan {
            shared: self.shared.cleared(),
            ..Scan::default()
        }
    }
}

fn invalidate_analysis(
    magnetic: &mut MagneticState,
    scan: &mut Scan,
    text: &mut TextActions,
    bounds: Rect,
) -> bool {
    magnetic.invalidate_pixels();
    // A replacement may cover more than the pointer, even a whole HDR monitor.
    // A deferred scan has no old pixels, so let its first read go ahead.
    if matches!(scan.reading, Some(scan::ScanRead::Pending(_)))
        || !scan
            .region
            .as_ref()
            .is_some_and(|r| region_bounds(r).intersect(&bounds).is_some())
    {
        return false;
    }
    text.cancel();
    *scan = scan.cleared();
    true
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

/// Session luma shared by magnetic edges and the zone panel worker.
#[derive(Default)]
enum MagneticPixels {
    /// Neither a snap nor a window lacking native parts has needed the pixels.
    #[default]
    Idle,
    /// An edge or panel needs this grid once the monitor pictures settle.
    Waiting(Rect),
    /// GPU read-back in flight, started lazily on the first hover/drag.
    Reading(LumaReadback),
    /// 1-byte/px luma grid ready in CPU memory, anchored at `MagneticState::origin`.
    Ready(Arc<LumaGrid>),
    /// Read-back failed; window-rect snapping continues without retrying.
    Failed,
}

/// Why [`State::magnetic_snap_point`] is being evaluated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SnapTrigger {
    /// A real pointer move during drag/resize: updates speed history and obeys the speed gate.
    Move,
    /// Modifier state changed mid-drag without moving the pointer (e.g. Ctrl pressed/released):
    /// does not inject a synthetic move sample into [`SnapGate`].
    Recheck,
    /// Mouse button released: ignores speed, still respects Ctrl and arrow-nudge bypasses.
    Release,
}
// The magnetic edges' fades, pulse and flight: the motion table's ([`magnet_motion`]).
use magnet_motion::{
    DRAG_FADE_IN_S, DRAG_FADE_OUT_S, Flight, HOVER_FADE_IN_S, HOVER_FADE_OUT_S, SNAP_PULSE_MS,
};
/// Acquire reach when hovering before a drag to catch start corners/edges, in DIPs.
const START_SNAP_REACH_DIP: f32 = 5.0;
/// Sticky release reach once locked onto a start corner/edge while hovering, in DIPs.
const START_SNAP_RELEASE_DIP: f32 = 7.0;
/// Acquire reach during a drag or handle resize, in DIPs (slightly less aggressive than
/// `SNAP_REACH_DIP` so stray UI lines do not grab mid-drag).
const DRAG_SNAP_REACH_DIP: f32 = 5.0;
/// Sticky release reach once locked onto an edge during a drag or handle resize, in DIPs.
const DRAG_SNAP_RELEASE_DIP: f32 = 6.5;
/// Hover pointer speed above which pre-drag snapping stays disengaged so normal sweeps across
/// the screen never catch on edges, in DIPs per second.
const HOVER_SNAP_SPEED_DIP_PER_S: f32 = 450.0;
/// Distance the pointer must move away from a detented corner before that corner can trigger
/// the one-shot magnetic detent again, in DIPs.
const DETENT_REARM_DIP: f32 = 12.0;
/// Minimum interval between one-shot corner detents so closely packed corners never ping-pong.
const DETENT_COOLDOWN: Duration = Duration::from_millis(200);

/// Smooth 240 Hz animation state for the pre-drag magnetic corner viewfinder (native
/// hardware cursor stays untouched and 0-latency at all times).
struct HoverVisual {
    /// Smoothly gliding viewfinder position in virtual-desktop subpixels.
    pos: PointF,
    /// Its flight to the corner of `ghost`: where `pos` comes from.
    flight: Flight,
    /// Last stepped timestamp for frame-rate-independent smoothing.
    last_step: Instant,
    /// Viewfinder visibility (`0.0` hidden .. `1.0` fully closed-in and opaque).
    presence: f32,
    /// Last locked point-mode guides (kept while dissolving out on release).
    ghost: SnapGuides,
    /// True while dissolving out after breaking free from the snap.
    releasing: bool,
}

/// Smooth 240 Hz fade state for active drag/resize magnetic edge guides.
struct DragVisual {
    /// Last stepped timestamp.
    last_step: Instant,
    /// Luminous edge glow visibility (`0.0` hidden .. `1.0` full).
    presence: f32,
    /// Last snapped drag guides (kept briefly while dissolving out on unsnap).
    ghost: SnapGuides,
    /// True while dissolving out after unsnapping mid-drag.
    releasing: bool,
}

/// Per-session state for opt-in magnetic edge snapping (`[screenshots] magnetic_edges`).
#[derive(Default)]
struct MagneticState {
    #[cfg(test)]
    search_both: bool,
    #[cfg(test)]
    samples: std::cell::Cell<usize>,
    gate: SnapGate,
    /// Separate hover speed gate so fast cursor sweeps before clicking never catch on edges.
    hover_gate: SnapGate,
    pixels: MagneticPixels,
    /// Shared by cards and panels, even when snapping started the read.
    pixel_wake: Option<snip_capture::Wake>,
    /// Reusable luma byte buffer within the session so `take_clean` invalidation avoids
    /// re-faulting 8.3 MB at 4K; dropped when the session ends (zero idle memory).
    spare_luma: Vec<u8>,
    origin: Point,
    /// Desktop window rectangles cached once for this session so mouse moves do not allocate;
    /// from `zone_start` on, the zones of the window under the pointer ([`zones`]).
    window_rects: Vec<Rect>,
    /// Where the zones' rectangles begin in `window_rects`, once there are any.
    zone_start: Option<usize>,
    /// True when window rects were deferred past Frame 1 and must be populated lazily.
    rects_deferred: bool,
    guides: Option<SnapGuides>,
    /// Active smooth hover viewfinder state for pre-drag start-corner snapping.
    hover_visual: Option<HoverVisual>,
    /// Active smooth fade state for drag/resize edge snapping.
    drag_visual: Option<DragVisual>,
    /// Corner most recently pulled onto by the one-shot magnetic detent: never fires again for
    /// this corner until the pointer leaves past [`DETENT_REARM_DIP`], so moving away is free.
    detented_corner: Option<Point>,
    /// Timestamp of the last one-shot detent pull (prevents ping-pong on adjacent corners).
    last_detent: Option<Instant>,
    /// Expected synthetic `WM_MOUSEMOVE` coordinate from our own `move_cursor` call so it is
    /// not counted as user pointer speed.
    synthetic_move: Option<Point>,
    /// When a snapped axis last newly landed, driving the brief lock-in pulse.
    pulse_since: Option<Instant>,
    /// Last snapped `(x, y)` coordinates, so only a new lock triggers a pulse.
    last_snapped: (Option<i32>, Option<i32>),
    /// Last raw pointer position processed during a drag, so `catch_up_pointer` does not
    /// treat a snapped corner as a new mouse move.
    last_raw: Option<Point>,
}

impl MagneticState {
    fn for_windows(windows: &[WindowInfo], layout: &Layout, rects_deferred: bool) -> Self {
        let mut window_rects: Vec<Rect> = windows.iter().map(|w| w.bounds).collect();
        window_rects.extend(layout.monitors().iter().map(|m| m.bounds));
        Self {
            window_rects,
            rects_deferred,
            ..Self::default()
        }
    }

    fn ensure_window_rects(
        &mut self,
        layout: &Layout,
        test_mode: bool,
        snapshot_windows: fn() -> Vec<WindowInfo>,
    ) {
        if !self.rects_deferred {
            return;
        }
        let rects = if test_mode {
            snapshot_windows().into_iter().map(|w| w.bounds).collect()
        } else {
            window_rects_snapshot()
        };
        self.set_window_rects(rects, layout);
    }

    fn set_window_rects(&mut self, mut rects: Vec<Rect>, layout: &Layout) {
        let zones = self
            .zone_start
            .map(|start| &self.window_rects[start.min(self.window_rects.len())..]);
        if let Some(zones) = zones {
            rects.reserve(layout.monitors().len() + zones.len());
        }
        rects.extend(layout.monitors().iter().map(|m| m.bounds));
        if let Some(zones) = zones {
            self.zone_start = Some(rects.len());
            rects.extend_from_slice(zones);
        }
        self.window_rects = rects;
        self.rects_deferred = false;
    }

    /// The zones of the window under the pointer become snap targets in place of the last
    /// window's; the room they took is kept, so this allocates only to grow it.
    fn set_zone_rects(&mut self, zones: impl Iterator<Item = Rect>) {
        let start = *self.zone_start.get_or_insert(self.window_rects.len());
        self.window_rects.truncate(start);
        self.window_rects.extend(zones);
    }

    fn start_pixels(&mut self, frozen: &Frozen, bounds: Rect) {
        if !matches!(
            self.pixels,
            MagneticPixels::Idle | MagneticPixels::Waiting(_)
        ) {
            return;
        }
        if frozen.clean_pending_in(bounds) {
            self.pixels = MagneticPixels::Waiting(bounds);
            return;
        }
        self.origin = Point {
            x: bounds.left,
            y: bounds.top,
        };
        let reuse = std::mem::take(&mut self.spare_luma);
        self.pixels = match start_luma_read(frozen, bounds, reuse) {
            Ok(mut readback) => {
                if let Some(wake) = &self.pixel_wake {
                    readback.wake_with(wake.clone());
                }
                MagneticPixels::Reading(readback)
            }
            Err(e) => {
                warn!("magnetic edges: cannot read frozen screen back: {e}");
                MagneticPixels::Failed
            }
        };
    }

    fn invalidate_pixels(&mut self) {
        match std::mem::take(&mut self.pixels) {
            MagneticPixels::Reading(rb) => {
                let buf = rb.into_buffer();
                if !buf.is_empty() {
                    self.spare_luma = buf;
                }
            }
            MagneticPixels::Ready(grid) => {
                if let Ok(grid) = Arc::try_unwrap(grid)
                    && !grid.luma.is_empty()
                {
                    self.spare_luma = grid.luma;
                }
            }
            // A partial reply can leave the grid waiting for another monitor.
            other => self.pixels = other,
        }
    }

    fn poll_pixels(&mut self, wait: bool) {
        if let MagneticPixels::Reading(readback) = &mut self.pixels {
            let outcome = if wait {
                readback.wait().map(Some)
            } else {
                readback.poll()
            };
            match outcome {
                Ok(Some(grid)) => self.pixels = MagneticPixels::Ready(Arc::new(grid)),
                Ok(None) => {}
                Err(e) => {
                    warn!("magnetic edges: pixel read-back failed: {e}");
                    self.pixels = MagneticPixels::Failed;
                }
            }
        }
    }

    fn ready_luma(&self) -> Option<&LumaGrid> {
        match &self.pixels {
            MagneticPixels::Ready(g) => Some(g),
            MagneticPixels::Idle
            | MagneticPixels::Waiting(_)
            | MagneticPixels::Reading(_)
            | MagneticPixels::Failed => None,
        }
    }

    /// Hover and mouse-down must agree on the start corner. Keep each axis inside its
    /// release distance and probe for the other from the held edge.
    fn start_guides(&self, raw: Point, scale: u32, acquire_px: i32) -> SnapGuides {
        let release_px = dip_to_px(START_SNAP_RELEASE_DIP, scale).max(acquire_px);
        let sample_len_px = dip_to_px(SAMPLE_LEN_DIP, scale).max(1);
        let prev_hover = self.guides.filter(|g| g.is_point());
        let keep_x = prev_hover
            .and_then(|g| g.x.map(|x| (x, g.dir[0])))
            .filter(|&(x, _)| x.abs_diff(raw.x) <= release_px.unsigned_abs());
        let keep_y = prev_hover
            .and_then(|g| g.y.map(|y| (y, g.dir[1])))
            .filter(|&(y, _)| y.abs_diff(raw.y) <= release_px.unsigned_abs());

        let (sx, sy, dir_x, dir_y) = if let (Some((x, dx)), Some((y, dy))) = (keep_x, keep_y) {
            (Some(x), Some(y), dx, dy)
        } else {
            let probe = Point {
                x: keep_x.map_or(raw.x, |(x, _)| x),
                y: keep_y.map_or(raw.y, |(y, _)| y),
            };
            let origin = self.origin;
            let luma = self.ready_luma();
            let result = snap_start_point(
                probe,
                acquire_px,
                sample_len_px,
                &self.window_rects,
                |x, y| {
                    let g = luma?;
                    g.sample(x.checked_sub(origin.x)?, y.checked_sub(origin.y)?)
                },
            );
            let (sx, dir_x) = match keep_x {
                Some((x, dx)) => (Some(x), if dx != 0 { dx } else { result.dir_x }),
                None => (result.x, result.dir_x),
            };
            let (sy, dir_y) = match keep_y {
                Some((y, dy)) => (Some(y), if dy != 0 { dy } else { result.dir_y }),
                None => (result.y, result.dir_y),
            };
            (sx, sy, dir_x, dir_y)
        };
        let snapped_pt = Point {
            x: sx.unwrap_or(raw.x),
            y: sy.unwrap_or(raw.y),
        };
        SnapGuides {
            corner: snapped_pt,
            anchor: snapped_pt,
            x: sx,
            y: sy,
            pulse: 0,
            fade: 255,
            pos_qpx: None,
            dir: [dir_x, dir_y],
            tether: None,
        }
    }

    fn end_drag(&mut self) {
        self.gate.end_drag();
        self.guides = None;
        self.hover_visual = None;
        self.drag_visual = None;
        self.synthetic_move = None;
        self.pulse_since = None;
        self.last_snapped = (None, None);
        self.last_raw = None;
    }

    /// Advances smooth 240 Hz animations for both the pre-drag corner viewfinder and active
    /// drag-edge glow at `now`. Returns `true` while still animating and needing another
    /// compositor frame.
    fn step_visuals(&mut self, now: Instant, animations: bool) -> bool {
        let mut moving = false;

        if let Some(vis) = &mut self.hover_visual {
            let dt = now
                .saturating_duration_since(vis.last_step)
                .as_secs_f32()
                .min(0.05);
            vis.last_step = now;
            if !animations {
                if vis.releasing {
                    self.hover_visual = None;
                } else {
                    vis.pos = PointF {
                        x: vis.ghost.corner.x as f32,
                        y: vis.ghost.corner.y as f32,
                    };
                    vis.presence = 1.0;
                }
            } else if vis.releasing {
                vis.pos = vis.flight.at(now);
                vis.presence = (vis.presence - dt / HOVER_FADE_OUT_S).max(0.0);
                if vis.presence <= 0.002 {
                    self.hover_visual = None;
                } else {
                    moving = true;
                }
            } else {
                vis.pos = vis.flight.at(now);
                vis.presence = (vis.presence + dt / HOVER_FADE_IN_S).min(1.0);
                if vis.flight.landed(now) && vis.presence >= 0.998 {
                    vis.presence = 1.0;
                } else {
                    moving = true;
                }
            }
        }

        if let Some(vis) = &mut self.drag_visual {
            let dt = now
                .saturating_duration_since(vis.last_step)
                .as_secs_f32()
                .min(0.05);
            vis.last_step = now;
            if !animations {
                if vis.releasing {
                    self.drag_visual = None;
                } else {
                    vis.presence = 1.0;
                }
            } else if vis.releasing {
                vis.presence = (vis.presence - dt / DRAG_FADE_OUT_S).max(0.0);
                if vis.presence <= 0.002 {
                    self.drag_visual = None;
                } else {
                    moving = true;
                }
            } else {
                vis.presence = (vis.presence + dt / DRAG_FADE_IN_S).min(1.0);
                if vis.presence < 0.998 {
                    moving = true;
                } else {
                    vis.presence = 1.0;
                }
            }
        }

        moving
    }

    /// Builds the render-ready [`SnapGuides`] snapshot at `now`.
    fn view_guides(
        &self,
        now: Instant,
        raw_pointer: Option<Point>,
        animations: bool,
    ) -> Option<SnapGuides> {
        let pulse = self.pulse_u8(now, animations);
        if let Some(vis) = &self.drag_visual {
            let fade = (vis.presence * 255.0).round().clamp(0.0, 255.0) as u8;
            return (fade > 0).then_some(SnapGuides {
                pulse,
                fade,
                pos_qpx: None,
                dir: [0, 0],
                tether: None,
                ..vis.ghost
            });
        }
        if let Some(g) = self.guides
            && !g.is_point()
        {
            return Some(SnapGuides {
                pulse,
                fade: 255,
                pos_qpx: None,
                dir: [0, 0],
                tether: None,
                ..g
            });
        }
        if let Some(vis) = &self.hover_visual {
            let fade = (vis.presence * 255.0).round().clamp(0.0, 255.0) as u8;
            let pos_qpx = Some([
                (vis.pos.x * 4.0).round() as i32,
                (vis.pos.y * 4.0).round() as i32,
            ]);
            let tether = (!vis.releasing).then_some(raw_pointer).flatten();
            return (fade > 0).then_some(SnapGuides {
                pulse,
                fade,
                pos_qpx,
                tether,
                ..vis.ghost
            });
        }
        self.guides.map(|g| SnapGuides {
            pulse,
            fade: 255,
            pos_qpx: None,
            tether: None,
            ..g
        })
    }

    /// Quantized lock-in pulse strength (`0..=255`) at `now`.
    fn pulse_u8(&self, now: Instant, animations: bool) -> u8 {
        if !animations
            || (self.guides.is_none() && self.hover_visual.is_none() && self.drag_visual.is_none())
        {
            return 0;
        }
        let Some(since) = self.pulse_since else {
            return 0;
        };
        let elapsed_ms = now.saturating_duration_since(since).as_secs_f32() * 1000.0;
        if elapsed_ms >= SNAP_PULSE_MS {
            return 0;
        }
        let rem = 1.0 - elapsed_ms / SNAP_PULSE_MS;
        (rem * rem * 255.0).round().clamp(0.0, 255.0) as u8
    }

    /// Whether the lock-in pulse is still animating at `now`.
    fn pulse_running(&self, now: Instant, animations: bool) -> bool {
        self.pulse_u8(now, animations) > 0
    }
}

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
    /// A hint whose time is up, while it fades out ([`Motion::hint_fade`]).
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
    /// True while this session is still allowed to restore foreground back to `shown_over`
    /// on close/hide. Permanently revoked (`false`, and `shown_over = 0`) on any confirmed
    /// foreign foreground switch (`FocusLeft`, `ForegroundChanged`, `BoundForeground::Foreign`)
    /// or `SaveAs` modal dialog.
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

impl SessionMode {
    /// Whether this mode is the Record (video) side.
    fn is_recording(&self) -> bool {
        matches!(self, SessionMode::Record { .. })
    }

    /// The active colour picker, if any.
    fn picker(&self) -> Option<&Picker> {
        match self {
            SessionMode::Picker { picker, .. } => Some(picker),
            _ => None,
        }
    }

    /// Whether the standing overlay toolbar includes "Start recording".
    fn record_action(&self, video_available: bool, mode: Mode) -> RecordAction {
        match self {
            SessionMode::Snip {
                unified_overlay: true,
                ..
            } if video_available && mode != Mode::Freeform => RecordAction::Available,
            _ => RecordAction::Hidden,
        }
    }
}

impl Session {
    /// True when this session is bound to a verified full-screen game (or opened under an
    /// unverified full-screen game check) and must run under the fail-closed foreground state
    /// machine. Ordinary desktop sessions return `false` and follow the `20f6f5e` foreground
    /// path.
    pub(super) fn is_game_session(&self) -> bool {
        self.restore_over_game
            || self.full_screen_game.is_some()
            || self.open_full_screen_app.1
            || self.game_check_unverified
    }

    /// Permanently revokes permission to restore foreground back to `shown_over` (e.g. after
    /// a confirmed foreign switch or when opening a modal Save As dialog).
    pub(super) fn revoke_restore(&mut self) {
        self.restore_allowed = false;
        self.shown_over = 0;
    }

    /// Whether this session is on the Snip (screenshot) side.
    fn is_snip(&self) -> bool {
        matches!(self.mode, SessionMode::Snip { .. })
    }

    fn copy_action(&self, shift: bool) -> fn(Region, Option<Document>) -> OverlayResult {
        if self.is_snip() && self.markup.copy_as_png_file(shift) {
            OverlayResult::CopyPngFile
        } else {
            OverlayResult::Copy
        }
    }

    /// Whether this session is on the Record (video) side.
    fn is_recording(&self) -> bool {
        self.mode.is_recording()
    }

    /// Whether this session is in Text extractor mode.
    fn is_extractor(&self) -> bool {
        matches!(self.mode, SessionMode::Extractor { .. })
    }

    /// The Text extractor's switches when in Text extractor mode.
    fn extractor_options(&self) -> Option<ExtractorOptions> {
        match &self.mode {
            SessionMode::Extractor { options, .. } => Some(*options),
            _ => None,
        }
    }

    /// Mutable access to the Text extractor's switches when in Text extractor mode.
    fn extractor_options_mut(&mut self) -> Option<&mut ExtractorOptions> {
        match &mut self.mode {
            SessionMode::Extractor { options, .. } => Some(options),
            _ => None,
        }
    }

    /// Whether Back or Esc in Text extractor returns to a saved Snip session.
    fn can_return_to_snip(&self) -> bool {
        matches!(
            self.mode,
            SessionMode::Extractor {
                return_to_snip: Some(_),
                ..
            }
        )
    }

    /// Whether the colour picker currently replaces the capture bar.
    fn is_picker(&self) -> bool {
        matches!(self.mode, SessionMode::Picker { .. })
    }

    /// The active colour picker, if any.
    fn picker(&self) -> Option<&Picker> {
        self.mode.picker()
    }

    /// Whether the colour picker was opened by its own key, with no capture bar to go back
    /// to ([`Picker::can_return`]).
    fn picker_by_key(&self) -> bool {
        self.picker().is_some_and(|p| !p.can_return)
    }

    /// Mutable access to the active colour picker, if any.
    fn picker_mut(&mut self) -> Option<&mut Picker> {
        match &mut self.mode {
            SessionMode::Picker { picker, .. } => Some(picker),
            _ => None,
        }
    }

    /// [`Session::picker_mut`], with the frozen screen it reads.
    fn picker_and_frozen(&mut self) -> Option<(&mut Picker, Option<&Frozen>)> {
        match &mut self.mode {
            SessionMode::Picker { picker, .. } => Some((picker, self.frozen.as_ref())),
            _ => None,
        }
    }

    /// Use a pause in a drag to queue the GPU copy. No mapping, clipboard access or
    /// extra wake-up here. A mouse reporting at 125 Hz can stand still for 8 ms
    /// between moves, so wait longer before spending a staging texture. Limit the
    /// speculative copy to 1 MiB of pixels and bound the height even for thin drags.
    fn prepare_drag_read(&mut self, now: Instant) {
        let Some(rect) = self.selection.dragging_rect().filter(|r| {
            matches!(
                self.mode,
                SessionMode::Snip {
                    quick_markup: false,
                    unified_overlay: false
                }
            ) && self.selection.drag_counts()
                && r.width() <= 512
                && r.height() <= 512
        }) else {
            self.drag_read = None;
            return;
        };
        match &self.drag_read {
            Some(DragRead::Tried(r, _)) if *r == rect => return,
            Some(DragRead::Still(r, since)) if *r == rect => {
                if now.duration_since(*since) < Duration::from_millis(10) {
                    return;
                }
            }
            _ => {
                self.drag_read = Some(DragRead::Still(rect, now));
                return;
            }
        }
        if let Some(frozen) = &self.frozen
            && let Some(read) = DragRead::start(frozen, &Region::Rect(rect), &mut self.drag_read)
        {
            self.drag_read = Some(DragRead::Tried(rect, read.ok()));
        }
    }

    /// Whether Quick mark-up is currently enabled (only possible in Snip mode).
    #[cfg(test)]
    fn quick_markup(&self) -> bool {
        matches!(
            self.mode,
            SessionMode::Snip {
                quick_markup: true,
                ..
            }
        )
    }

    /// Whether a finished screenshot selection stays standing with handles and the markup
    /// toolbar: Quick mark-up or combined capture mode in Snip mode, and as long as
    /// something is drawn. Quick markup turned off then counts for the next picture: this
    /// one never goes out by itself, without what the drawing hides.
    fn keeps_selection(&self) -> bool {
        matches!(
            self.mode,
            SessionMode::Snip {
                quick_markup,
                unified_overlay,
            } if quick_markup || unified_overlay || self.markup.has_drawing()
        )
    }
}

/// A failed allocation is retried at confirm only, never on every stationary frame.
enum DragRead {
    Still(Rect, Instant),
    Tried(Rect, Option<Readback>),
}

impl DragRead {
    /// Start only once every monitor supplying pixels is settled. A later
    /// answer on a different monitor cannot change the confirmed region.
    fn start(
        frozen: &Frozen,
        region: &Region,
        prepared: &mut Option<Self>,
    ) -> Option<Result<Readback, snip_capture::CaptureError>> {
        if frozen.clean_pending_in(region_bounds(region)) {
            return None;
        }
        Some(
            prepared
                .take()
                .and_then(|d| d.for_region(region))
                .map_or_else(|| snip_capture::start_read(frozen, region), Ok),
        )
    }

    /// A final move or a snap at release can change even a stationary drag.
    fn for_region(self, region: &Region) -> Option<Readback> {
        match self {
            Self::Tried(r, read) if *region == Region::Rect(r) => read,
            _ => None,
        }
    }
}

/// Where the dim of an open overlay is.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Stage {
    /// The windows are about to show, the dim to rise: it shows at opacity 0.
    Before,
    /// The compositor fades the dim in, from `since` over [`DIM_TIME`].
    Entering { since: Instant },
    /// The dim has risen (or rose at once, with Windows' "Animation effects" off): it shows
    /// at full opacity.
    Settled,
}

/// The colour picker's linear dim fade (over [`PICKER_DIM_TIME`]).
#[derive(Debug, Clone, Copy, PartialEq)]
struct PickerDim {
    from: f32,
    to: f32,
    since: Instant,
}

impl PickerDim {
    /// The dim's opacity share at `now` (`0.0..=1.0`).
    fn at(&self, now: Instant) -> f32 {
        let raw =
            now.saturating_duration_since(self.since).as_secs_f32() / PICKER_DIM_TIME.as_secs_f32();
        if raw >= 1.0 {
            return self.to;
        }
        self.from + (self.to - self.from) * raw
    }

    /// True while the curve has not reached [`PICKER_DIM_TIME`] yet.
    fn running(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.since) < PICKER_DIM_TIME
    }
}

/// The session's current dim opacity share (`0.0..=1.0`) at `now`, accounting for both the
/// entrance stage and any active or settled colour-picker dim fade.
fn session_dim_opacity(s: &Session, now: Instant) -> f32 {
    if let Some(pd) = s.picker_dim {
        pd.at(now)
    } else if s.is_picker() {
        0.0
    } else {
        fade::over_opacity(s.stage, now)
    }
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

impl Exit {
    /// The capture bar as it fades out at `now` while held, and its opacity; `None` once
    /// gone, without a hold, or without animations.
    fn leaving_at(&self, now: Instant) -> Option<(std::sync::Arc<Bar>, f32)> {
        self.held?;
        let (bar, since) = self.leaving.as_ref()?;
        let opacity = snip_render::quick_leave(now.saturating_duration_since(*since), true)?;
        Some((std::sync::Arc::clone(bar), opacity))
    }

    /// The standing mark-up toolbar morphing into the counting record bar at `now`, plus
    /// whether the morph is still in flight (`true`) or settled at `t = 1.0` awaiting hold
    /// release (`false`).
    fn record_morph_at(&self, now: Instant) -> (Option<snip_render::RecordMorph>, bool) {
        if self.held.is_none() {
            return (None, false);
        }
        let Some(m) = self.record_morph.as_ref() else {
            return (None, false);
        };
        let elapsed = now.saturating_duration_since(m.since).as_secs_f32() * 1000.0;
        let t = snip_render::record_morph_share(elapsed);
        let moving = elapsed < snip_render::RECORD_MORPH_MS as f32;
        (
            Some(snip_render::RecordMorph {
                from: std::sync::Arc::clone(&m.from),
                to: std::sync::Arc::clone(&m.to),
                state: m.state,
                t,
            }),
            moving,
        )
    }

    /// The selection frame's fade-out opacity (`1.0 -> 0.0`) at `now` while held during a
    /// recording hand-off, `None` once faded out or without a hold.
    fn exiting_marks_fade_at(&self, now: Instant) -> Option<f32> {
        self.held?;
        let since = self.marks_exit?;
        let elapsed = now.saturating_duration_since(since).as_secs_f32() * 1000.0;
        let raw = elapsed / snip_render::MARKS_EXIT_MS as f32;
        if raw >= 1.0 {
            return None;
        }
        Some((1.0 - snip_render::decelerate(raw)).clamp(0.0, 1.0))
    }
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
    /// Whether a window belongs to snip's process ([`window_of_this_process`]; tests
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
    /// The time spent in presents since [`State::show`] last reset it, for
    /// [`ShowSteps::present_ms`].
    presenting: Duration,
    /// [`State::paint_hidden`] runs: only the picture layers that keep what is painted while
    /// hidden are painted (surfaces), and the dim's bands set; no marks.
    pictures_only: bool,
    /// Of `presenting`, the waits for the graphics card before the marks came, for
    /// [`ShowSteps::unveil_wait_ms`].
    unveil_wait: Duration,
    /// Of the first visible frame's paint, its parts ([`ShowSteps::parts`]).
    first_parts: FirstParts,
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
    /// Opt-in policy for skipping `frame_drawn` on clean marks
    /// ([`paint::unveil_skip_enabled`]; tests replace it).
    unveil_skip: fn() -> bool,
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
    /// Monotonic session counter incremented on each `State::show`.
    next_session_id: u64,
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
    /// Counts invocations of the single foreground guard (`State::bound_check_with`) in debug
    /// and test builds so tests can assert that every decision point routes through the guard.
    #[cfg(any(debug_assertions, test))]
    bound_guard_checks: Cell<u64>,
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
    latch: LateLatch,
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
    /// The last session was on the Record side ([`record::REMEMBER_RECORD_SIDE`]).
    video_last: bool,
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

/// Cached Windows look & interaction settings shared across captures until a system broadcast
/// invalidates them. Energy saver is checked live (~1 µs) so battery-saver flips apply at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SystemLook {
    dark: bool,
    accent: [u8; 4],
    transparency_effects: bool,
    energy_saver: bool,
    animations: bool,
    hover_time: Duration,
}

impl SystemLook {
    fn query() -> SystemLook {
        let dark = snip_win::is_dark_mode();
        SystemLook {
            dark,
            accent: snip_render::contrast::accent_for_theme(dark),
            transparency_effects: snip_win::transparency_effects_enabled(),
            energy_saver: snip_win::energy_saver_on(),
            animations: snip_win::animations_enabled(),
            hover_time: snip_win::mouse_hover_time(),
        }
    }
}

/// How a turn of the app's loop that paints a frame came: when its wait returned, and the
/// messages it handled before the frame (none when the frame goes first,
/// [`Overlay::paints_first`]).
#[derive(Debug, Clone, Copy)]
pub(crate) struct FrameTurn {
    pub woke: Instant,
    /// `woke` in `QueryPerformanceCounter` ticks, while the frame trace is on
    /// ([`crate::frame_trace`]).
    pub woke_qpc: Option<i64>,
    pub messages: u32,
    pub handling: Duration,
}

/// Writes the frame trace's lines of the press that just ended ([`frame_trace`]).
fn flush_trace(trace: &mut Option<FrameTrace>) {
    if let Some(t) = trace {
        t.flush();
    }
}

fn failed(context: &'static str) -> WinError {
    WinError::new(context, E_INVALIDARG.0)
}

fn win(context: &'static str) -> impl FnOnce(windows::core::Error) -> WinError {
    move |e| WinError::new(context, e.code().0)
}

/// Install each monitor's image before constructing the session.
fn bind_for_show<W>(
    windows: &mut [W],
    slot: impl Fn(&mut W) -> &mut Option<Image>,
    mut prepare: impl FnMut(&mut W) -> Result<Image, WinError>,
    excluded: bool,
    retire_noted: &mut bool,
) -> Result<(), WinError> {
    let result = windows.iter_mut().try_for_each(|w| {
        let image = prepare(w)?;
        *slot(w) = Some(image);
        Ok(())
    });
    if result.is_err() {
        // There is no session to hide on this failure. Release any earlier
        // bindings and retire windows excluded by await_clean.
        for w in windows {
            *slot(w) = None;
        }
        *retire_noted |= excluded;
    }
    result
}

/// Run every release before deciding whether to submit the batch to DirectComposition.
fn commit_idle_releases(
    results: [Result<bool, WinError>; 4],
    commit: impl FnOnce() -> Result<(), WinError>,
) {
    // Surface trims are batched too. A layer can fail after releasing
    // some of its surfaces, so only skip an entirely untouched batch.
    if results.into_iter().any(|r| r.unwrap_or(true)) {
        let _ = commit();
    }
}

impl Overlay {
    /// Makes a renderer of its own (on the graphics card that drives the primary monitor)
    /// and one hidden window per monitor of `layout`. Call `snip_win::set_dpi_awareness`
    /// first.
    pub fn prepare(layout: &Layout) -> Result<Overlay, WinError> {
        Overlay::prepare_on(layout, Rc::new(Renderer::new(Backend::Hardware)?))
    }

    /// [`Overlay::prepare`] on `renderer`, which other windows share (Core's).
    pub fn prepare_on(layout: &Layout, renderer: Rc<Renderer>) -> Result<Overlay, WinError> {
        register_class();
        let state = Rc::new(RefCell::new(State {
            uia: Default::default(),
            built_on: renderer.generation(),
            renderer,
            hint_widths: Vec::new(),
            tip_timer_armed: Cell::new(false),
            layout: layout.clone(),
            windows: Vec::new(),
            session: None,
            exit: None,
            cursor_set: Cell::new(None),
            shown_pointer: None,
            shown_pointer_ms: None,
            cursor_fresh: Cell::new(false),
            fade_end: None,
            raised_ahead: Vec::new(),
            prepared_bar: None,
            boost_ahead: None,
            paints: 0,
            test_mode: false,
            animations_override: None,
            result: ResultSlot::new(),
            last_choices: None,
            desktop_check: snip_win::desktop_is_interactive,
            foreground: foreground_window,
            owns_window: window_of_this_process,
            full_screen_check: snip_win::full_screen_app_hwnd,
            take_foreground: snip_win::take_foreground,
            restore_foreground: restore_foreground_window,
            restore_foreground_on_helper: snip_win::restore_foreground_on_helper,
            restore_gate: snip_win::ForegroundGate::new(),
            monitor_hz: late_latch::monitor_hz,
            #[cfg(test)]
            compositor_clock: Layers::compositor_clock,
            hand_back: hand_back::hand_back,
            hand_back_due: false,
            free_clip: release_cursor_clip,
            on_activation_change: None,
            place: place_window,
            shown_check: window_shown,
            presenting: Duration::ZERO,
            pictures_only: false,
            unveil_wait: Duration::ZERO,
            first_parts: FirstParts::default(),
            frame_drawn,
            clear_wait: fade::clear_wait_gpu,
            dwm_flush: fade::dwm_flush_win32,
            #[cfg(test)]
            present_immediate: false,
            unveil_skip: paint::unveil_skip_enabled,
            show_steps: None,
            focus_now,
            set_focus,
            input_waiting,
            apply_system_cursor: apply_system_cursor_win32,
            take_foreground_on_helper: snip_win::take_foreground_on_helper,
            foreground_gate: snip_win::ForegroundGate::new(),
            foreground_pending: None,
            pending_game_pointer: None,
            cancelled_foreground: std::collections::VecDeque::new(),
            foreground_generation: 0,
            confirmed_take_generation: 0,
            next_session_id: 0,
            current_session_id: 0,
            session_restore_revoke: snip_win::RestoreRevoke::new(),
            restore_generation: 0,
            exit_restore_pending: None,
            reusable_take_reply: None,
            reusable_restore_reply: None,
            restore_revoked: false,
            #[cfg(any(debug_assertions, test))]
            bound_guard_checks: Cell::new(0),
            pointer_now: cursor_pos,
            window_at,
            move_cursor: nudge::move_cursor,
            move_history: snip_win::move_history_into,
            scan_wake: None,
            message_time: snip_win::message_time,
            capture_excluded: false,
            show_chrome: snip_win::demo_show_chrome(),
            retire_noted: false,
            latch: LateLatch::new(),
            lens_clock: LatchTimer::new(),
            move_at: None,
            move_warped: false,
            move_by_clock: false,
            hover_watch: None,
            turn: None,
            frame_turns: 0,
            markup_style: default_style(),
            tools: ToolMemory::default(),
            picker_format: ColorFormat::Hex,
            picker_copy_on_click: false,
            selection_magnifier: MagnifierMode::Ctrl,
            unified_overlay: false,
            magnetic_edges: false,
            rectangle_zones: RectangleZones::Parts,
            zones_light: ZonesLight::Settled,
            pins: true,
            zone_source: None,
            zones_hint_shown: 0,
            zones_hint_changed: None,
            lens_zoom: LensZoom::X6,
            magnifier_hint_shown: 0,
            magnifier_hint_changed: None,
            ctrl_now: ctrl_held,
            magnifier_slow_pointer: true,
            slow: slow_pointer::SlowPointer::default(),
            clip: slow_pointer::Clip::default(),
            raw_input: slow_pointer::RawInput::default(),
            video_available: false,
            video_next: false,
            record_fades: true,
            record_from_start_bar: true,
            record_bar_reveal_delay_ms: 0,
            full_screen_next: None,
            full_screen_game_next: None,
            full_screen_open_next: None,
            zone_game_next: None,
            zone_log_next: Default::default(),
            picker_next: false,
            record_quiet_game: false,
            record_countdown_override: None,
            key_from_hook: false,
            cancelled_by: None,
            closed_copy: false,
            video_last: false,
            picker_copy_format: PickerCopyFormat::Last,
            picker_last_copied: ColorFormat::Hex,
            copy_on_click_changed: None,
            extractor_options: ExtractorOptions {
                auto_copy: false,
                remove_line_breaks: true,
            },
            tool_keys: Arc::default(),
            extractor_changed: None,
            record_sound: (true, false),
            record_sound_changed: None,
            copy_text: |text, reply| copy_text_then("overlay", text, reply),
            open_address: |a| open_address_now("overlay", a),
            mouse_shift: false,
            mouse_ctrl: false,
            text: TextActions::new(false),
            text_sink: None,
            marks_px: 0,
            system_look: None,
            contrast_seen: snip_render::contrast::generation(),
            snapshot_windows: snip_capture::window_snapshot,
            last_hidden_scan_clear: false,
        }));
        let overlay = Overlay { state };
        overlay
            .state
            .borrow_mut()
            .make_windows(overlay.state_ptr())?;
        Ok(overlay)
    }

    fn state_ptr(&self) -> isize {
        Rc::as_ptr(&self.state) as isize
    }

    /// Shows the overlay over `frozen`, in `mode`, with Quick markup on or off.
    ///
    /// Does nothing when the overlay is already open or when the input
    /// desktop is not the user's (the lock screen). Rebuilds the windows first
    /// when `frozen` has another layout. `windows` are the windows Window mode can pick,
    /// front to back. It takes the keyboard focus ([`Activation::Focused`]).
    pub fn show(
        &mut self,
        frozen: Frozen,
        windows: Vec<WindowInfo>,
        mode: Mode,
        quick_markup: bool,
    ) -> Result<(), WinError> {
        self.show_with(frozen, windows, mode, quick_markup, Activation::Focused)
    }

    /// Like [`Overlay::show`], taking the focus or not as `activation` says.
    pub fn show_with(
        &mut self,
        frozen: Frozen,
        windows: Vec<WindowInfo>,
        mode: Mode,
        quick_markup: bool,
        activation: Activation,
    ) -> Result<(), WinError> {
        self.show_inner(
            frozen,
            windows,
            mode,
            quick_markup,
            activation,
            false,
            false,
        )
    }

    /// Like [`Overlay::show_with`] when the caller already verified
    /// [`snip_win::desktop_is_interactive`] on this turn (avoids a duplicate kernel desktop
    /// open/close on the hotkey → overlay show path).
    pub(crate) fn show_with_checked(
        &mut self,
        frozen: Frozen,
        windows: Vec<WindowInfo>,
        mode: Mode,
        quick_markup: bool,
        activation: Activation,
    ) -> Result<(), WinError> {
        self.show_inner(frozen, windows, mode, quick_markup, activation, true, false)
    }

    /// Like [`Overlay::show_with_checked`], using the zone worker's list on
    /// demand so frame 1 never waits on `EnumWindows` and DWM queries.
    pub(crate) fn show_with_lazy_windows(
        &mut self,
        frozen: Frozen,
        mode: Mode,
        quick_markup: bool,
        activation: Activation,
    ) -> Result<(), WinError> {
        self.show_inner(
            frozen,
            Vec::new(),
            mode,
            quick_markup,
            activation,
            true,
            true,
        )
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "internal show entry unifying desktop-check and lazy-window flags"
    )]
    fn show_inner(
        &mut self,
        frozen: Frozen,
        windows: Vec<WindowInfo>,
        mode: Mode,
        quick_markup: bool,
        activation: Activation,
        desktop_checked: bool,
        windows_deferred: bool,
    ) -> Result<(), WinError> {
        let ptr = self.state_ptr();
        let mut state = self.state.borrow_mut();
        if (!desktop_checked && !(state.desktop_check)()) || state.session.is_some() {
            return Ok(());
        }
        state.end_exit(false);
        // Another layout, or windows on a device lost since (an editor made the new one).
        if state.needs_windows(frozen.layout()) {
            state.rebuild(frozen.layout().clone(), ptr)?;
        }
        let shown = state.show(
            frozen,
            windows,
            mode,
            quick_markup,
            activation,
            None,
            windows_deferred,
        );
        if shown.is_err() {
            state.close();
        }
        shown
    }

    /// Shows the overlay over `frozen` as the Text extractor: a rectangle
    /// only, no Quick markup, its own capture bar with `options`' switches. The text of the
    /// rectangle dragged is recognised when the drag ends; [`Overlay::take_result`] then
    /// gives [`OverlayResult::TextCopied`] with "Automatically copy text" on. Otherwise as
    /// [`Overlay::show_with`]. Text recognition must be on ([`Overlay::set_text`]).
    pub fn show_extractor(
        &mut self,
        frozen: Frozen,
        options: ExtractorOptions,
        activation: Activation,
    ) -> Result<(), WinError> {
        self.show_extractor_inner(frozen, options, activation, false)
    }

    /// Like [`Overlay::show_extractor`] when the caller already verified
    /// [`snip_win::desktop_is_interactive`] on this turn.
    pub(crate) fn show_extractor_checked(
        &mut self,
        frozen: Frozen,
        options: ExtractorOptions,
        activation: Activation,
    ) -> Result<(), WinError> {
        self.show_extractor_inner(frozen, options, activation, true)
    }

    fn show_extractor_inner(
        &mut self,
        frozen: Frozen,
        options: ExtractorOptions,
        activation: Activation,
        desktop_checked: bool,
    ) -> Result<(), WinError> {
        let ptr = self.state_ptr();
        let mut state = self.state.borrow_mut();
        if (!desktop_checked && !(state.desktop_check)()) || state.session.is_some() {
            return Ok(());
        }
        state.end_exit(false);
        if state.needs_windows(frozen.layout()) {
            state.rebuild(frozen.layout().clone(), ptr)?;
        }
        state.extractor_options = options;
        let shown = state.show(
            frozen,
            Vec::new(),
            Mode::Rectangle,
            false,
            activation,
            Some(options),
            false,
        );
        if shown.is_err() {
            state.close();
        }
        shown
    }

    /// Shows the overlay over `frozen` straight in the colour picker, as its own key
    /// (Win+Shift+C) opens it: no dim, the picker's bar at the top of the monitor under the
    /// pointer, without Back (Esc closes the overlay), and the magnifier at the pointer from
    /// the first frame. Otherwise as [`Overlay::show_with`].
    pub fn show_picker(&mut self, frozen: Frozen, activation: Activation) -> Result<(), WinError> {
        self.show_picker_inner(frozen, activation, false)
    }

    /// Like [`Overlay::show_picker`] when the caller already verified
    /// [`snip_win::desktop_is_interactive`] on this turn.
    pub(crate) fn show_picker_checked(
        &mut self,
        frozen: Frozen,
        activation: Activation,
    ) -> Result<(), WinError> {
        self.show_picker_inner(frozen, activation, true)
    }

    fn show_picker_inner(
        &mut self,
        frozen: Frozen,
        activation: Activation,
        desktop_checked: bool,
    ) -> Result<(), WinError> {
        let ptr = self.state_ptr();
        let mut state = self.state.borrow_mut();
        if (!desktop_checked && !(state.desktop_check)()) || state.session.is_some() {
            return Ok(());
        }
        state.end_exit(false);
        if state.needs_windows(frozen.layout()) {
            state.rebuild(frozen.layout().clone(), ptr)?;
        }
        state.picker_next = true;
        let shown = state.show(
            frozen,
            Vec::new(),
            Mode::Rectangle,
            false,
            activation,
            None,
            false,
        );
        state.picker_next = false;
        if shown.is_err() {
            state.close();
        }
        shown
    }

    /// The Text extractor's switches when one changed on its bar since the last call, for
    /// Core to write to the settings (`[text] extractor_auto_copy`,
    /// `extractor_remove_line_breaks`).
    pub fn take_extractor_change(&mut self) -> Option<ExtractorOptions> {
        self.state.borrow_mut().extractor_changed.take()
    }

    /// The Start bar's sound switches when one changed since the last call, for Core to
    /// write to the settings (`[recording] system_sound`, `microphone`) before it makes the
    /// recording's job.
    pub fn take_record_sound_change(&mut self) -> Option<snip_ipc::AudioChanges> {
        self.state.borrow_mut().record_sound_changed.take()
    }

    /// Whether the overlay is open on its Record side. False while its state is in use.
    pub fn on_record_side(&self) -> bool {
        self.state
            .try_borrow()
            .is_ok_and(|s| s.session.as_ref().is_some_and(Session::is_recording))
    }

    /// Whether a standing selection in combined capture mode can start recording now: lets
    /// Core pre-warm `facet-video.exe` so clicking Record hands off without a cold-start gap.
    pub fn can_record_selection(&self) -> bool {
        self.state.try_borrow().is_ok_and(|s| {
            s.session.as_ref().is_some_and(|s| {
                matches!(
                    s.mode,
                    SessionMode::Snip {
                        unified_overlay: true,
                        ..
                    }
                ) && s.selection.region().is_some()
                    && s.selection.mode() != Mode::Freeform
            })
        })
    }

    /// What Start would record now, once the selection has settled (no drag and no handle
    /// held), on the Record side or in combined capture mode: lets Core have the helper make
    /// its encoder for this size before Start. `None` otherwise, and while the state is in
    /// use. Reads only.
    pub fn settled_record_selection(&self) -> Option<crate::record_flow::RecordSelection> {
        let s = self.state.try_borrow().ok()?;
        let session = s.session.as_ref()?;
        let combined = matches!(
            session.mode,
            SessionMode::Snip {
                unified_overlay: true,
                ..
            }
        );
        if !(session.is_recording() || combined) {
            return None;
        }
        let sel = &session.selection;
        if sel.dragging_anchor().is_some()
            || sel.adjusting().is_some()
            || sel.dragging_rect().is_some()
            || sel.mode() == Mode::Freeform
        {
            return None;
        }
        let region = sel.region()?;
        let monitors = s.layout.monitors().iter().map(|m| m.bounds).collect();
        record::record_selection(region, sel.mode(), sel.picked_window(), monitors)
    }

    /// Whether the last `OverlayResult::Record` came from the dedicated Record Start bar
    /// (`true`) or from combined capture mode (`false`).
    pub fn take_record_from_start_bar(&mut self) -> bool {
        self.state.try_borrow_mut().map_or(true, |mut s| {
            std::mem::replace(&mut s.record_from_start_bar, true)
        })
    }

    /// How long `facet-video.exe` should delay revealing its settled record bar so it lands
    /// pixel-for-pixel as the overlay finishes morphing its standing mark-up toolbar.
    pub fn take_record_bar_reveal_delay_ms(&mut self) -> u32 {
        self.state
            .try_borrow_mut()
            .map_or(0, |mut s| std::mem::take(&mut s.record_bar_reveal_delay_ms))
    }

    /// Whether the last `OverlayResult::Record` targets a full-screen app/game monitor and
    /// should run with `RecordJob::quiet_game = true`.
    pub fn take_record_quiet_game(&mut self) -> bool {
        self.state
            .try_borrow_mut()
            .is_ok_and(|mut s| std::mem::take(&mut s.record_quiet_game))
    }

    /// Optional countdown override for the last `OverlayResult::Record` (`Some(false)` for
    /// instant full-monitor fallback when foreground is refused).
    pub fn take_record_countdown_override(&mut self) -> Option<bool> {
        self.state
            .try_borrow_mut()
            .ok()
            .and_then(|mut s| s.record_countdown_override.take())
    }

    /// Notes whether the next overlay session opens over a full-screen app/game (and the
    /// monitor it covers, if known), so recordings started over that monitor set
    /// `RecordJob::quiet_game = true`.
    pub fn set_full_screen_app(&mut self, full_screen_app: Option<Option<Rect>>) {
        self.state.borrow_mut().full_screen_next = full_screen_app;
    }

    /// Notes whether the next overlay session opens over a full-screen game (and its monitor
    /// rect if known), independent of `[recording] game_mode`, for foreground helper safety
    /// and per-output VRR pacing.
    pub fn set_full_screen_game(&mut self, full_screen_game: Option<Option<Rect>>) {
        self.state.borrow_mut().full_screen_game_next = full_screen_game;
    }

    /// Passes `(foreground_hwnd, is_full_screen_app)` already computed by `App::capture`
    /// before freezing, so [`State::show`] reuses it whenever the foreground has not changed
    /// instead of repeating `SHQueryUserNotificationState` / cursor / clip queries on desktop.
    pub fn set_full_screen_open_check(&mut self, check: Option<(isize, bool)>) {
        self.state.borrow_mut().full_screen_open_next = check;
    }

    /// Reads the current foreground HWND through the overlay's foreground hook (mockable in
    /// tests) so `App::capture` can verify the bound game HWND is still in front after freeze.
    pub(crate) fn current_foreground(&self) -> isize {
        (self.state.borrow().foreground)()
    }

    /// True when `hwnd` is one of this overlay's windows or another window owned by Facet.
    pub(crate) fn owns_app_window(&self, hwnd: isize) -> bool {
        let state = self.state.borrow();
        state.is_app_hwnd(hwnd)
    }

    /// Notes the full-screen game's window (its zones id) the next session opens over
    /// without the focus: for that session no zone lights over it and none of its parts are
    /// asked for, until Space; `None` otherwise.
    pub fn set_zone_game(&mut self, window: Option<u64>) {
        self.state.borrow_mut().zone_game_next = window;
    }

    /// Signals that `facet-video.exe` has shown its recording chrome, releasing any active
    /// recording hand-off hold so the overlay dim lifts smoothly underneath the live
    /// recording border.
    pub fn release_record_hold(&mut self) {
        if let Ok(mut s) = self.state.try_borrow_mut() {
            s.release_record_hold();
        }
    }

    /// Aborts an active recording hand-off hold immediately when recording fails to start,
    /// skipping the minimum hold duration so the overlay does not finish morphing into a
    /// fake counting Record bar.
    pub fn cancel_record_hold(&mut self) {
        if let Ok(mut s) = self.state.try_borrow_mut() {
            s.cancel_record_hold();
        }
    }

    /// Whether the overlay is open. Not while it fades out after closing: a new capture can
    /// start then (call [`Overlay::end_exit`] before its freeze).
    pub fn is_open(&self) -> bool {
        self.state.borrow().session.is_some()
    }

    /// Keep a deferred opening separate from normal first-frame measurements.
    pub(crate) fn note_deferred(&self, trigger: Option<Instant>) -> bool {
        let mut state = self.state.borrow_mut();
        let Some(s) = state.session.as_mut().filter(|s| s.windows_hidden) else {
            return false;
        };
        let now = Instant::now();
        s.deferred_times = Some((trigger.unwrap_or(now), now));
        true
    }

    /// The windows a show over `layout` opens on, each with its monitor's bounds, for pins'
    /// chromes to be lent to ([`crate::pin::PinManager::cover`]); none when the show makes
    /// them first, or none are made yet.
    pub(crate) fn windows_for(&self, layout: &Layout) -> Vec<(isize, Rect)> {
        let state = self.state.borrow();
        if state.windows_unfit(layout) != (false, false) {
            return Vec::new();
        }
        state
            .windows
            .iter()
            .map(|w| (w.hwnd.0 as isize, w.monitor.bounds))
            .collect()
    }

    /// Makes the windows for `layout` now when a show over it would make them first (another
    /// layout, a device lost since, windows missing: [`State::needs_windows`]), so what is
    /// lent to them ahead of the show ([`Overlay::windows_for`]) is lent to the windows that
    /// show. Nothing while the overlay is open.
    pub(crate) fn ready_windows(&mut self, layout: &Layout) -> Result<(), WinError> {
        let ptr = self.state_ptr();
        let mut state = self.state.borrow_mut();
        let (stale, missing) = state.windows_unfit(layout);
        if state.session.is_some() || !(stale || missing) {
            return Ok(());
        }
        info!(
            stale,
            missing, "overlay: windows made again ahead of the show, for what is lent to them"
        );
        state.rebuild(layout.clone(), ptr)
    }

    /// Whether the overlay fades out after closing (see [`Overlay::end_exit`]).
    pub fn is_fading(&self) -> bool {
        self.state.try_borrow().is_ok_and(|s| s.exit.is_some())
    }

    /// Whether the fade after the overlay closed still has a frame of its own to present:
    /// the one without the bars and marks, on a window whose display could not take it
    /// when the overlay closed. After it, the compositor runs the fade with no more frames,
    /// and the UI thread is free for other windows.
    ///
    /// While the Text extractor's glow is held after it closed ([`State::finish_held`]), the
    /// frames that turn it are the overlay's own: only the first one, its bar starting to
    /// fade out, is needed, so the toast comes in over the bar as it goes (a cross-fade) as
    /// soon as the text is on the clipboard.
    pub fn exit_needs_frames(&self) -> bool {
        self.state.try_borrow().is_ok_and(|s| match &s.exit {
            None => false,
            Some(e) if e.held.is_some() => s.windows.iter().any(|w| {
                w.image.is_some()
                    && !w
                        .marks
                        .presented
                        .as_ref()
                        .is_some_and(Footprint::shows_exit)
            }),
            Some(_) => s.animating(),
        })
    }

    /// Ends the fade after the overlay closed, if one runs: the windows hide now, and this
    /// waits until the screen no longer shows them. Call it before a freeze, which would
    /// get them in the picture, and before a modal dialog, during which the fade's frames
    /// would stop.
    pub fn end_exit(&mut self) {
        let ended = self
            .state
            .try_borrow_mut()
            .is_ok_and(|mut state| state.end_exit(false));
        if ended {
            // SAFETY: plain call. On failure the next composition comes on its own anyway.
            let _ = unsafe { DwmFlush() };
        }
    }

    /// How the open overlay was shown; `None` when it is closed.
    pub fn activation(&self) -> Option<Activation> {
        self.state.borrow().session.as_ref().map(|s| s.activation)
    }

    /// True while an open focused overlay is waiting on a helper-thread foreground
    /// acquisition over a full-screen game: Core must route `Esc` through the keyboard hook
    /// until ownership arrives or the acquisition is cancelled so `Esc` never reaches the game.
    pub fn wants_hook_escape(&self) -> bool {
        self.state
            .try_borrow()
            .is_ok_and(|state| state.wants_hook_escape())
    }

    /// Registers a callback invoked whenever an open session's [`Activation`] changes
    /// (`Unfocused` <-> `Focused`), e.g. on cursor-trap breakout or focus fallback.
    /// The callback must not re-enter the overlay.
    pub fn set_on_activation_change(&mut self, on_change: impl Fn(Activation) + 'static) {
        self.state.borrow_mut().on_activation_change = Some(Box::new(on_change));
    }

    /// Whether the open overlay's arrows move a rectangle: its keyboard selection runs, or
    /// a rectangle stands selected with no button held. The keyboard hook then routes
    /// Ctrl+arrows to it too (their 10 px step), for an overlay without the focus.
    pub fn keyboard_selecting(&self) -> bool {
        self.state.try_borrow().is_ok_and(|state| {
            state
                .session
                .as_ref()
                .is_some_and(|s| s.selection.arrow_rect().is_some() && s.press.is_none())
        })
    }

    /// A key press from the keyboard hook, for an overlay shown [`Activation::Unfocused`],
    /// or `Esc` during (and right across the reply transition of) a pending game foreground
    /// acquisition, which gets no window key messages until ownership arrives. Ignored when
    /// the overlay is closed or has normal desktop focus. Afterwards [`Overlay::take_result`]
    /// tells whether it closed.
    pub fn on_hook_key(&mut self, key: OverlayKey) {
        let Ok(mut state) = self.state.try_borrow_mut() else {
            return;
        };
        let is_escape = key.vk == VK_ESCAPE.0;
        let allow = state
            .session
            .as_ref()
            .is_some_and(|s| s.activation == Activation::Unfocused || is_escape);
        if !allow {
            return;
        }
        // Single foreground guard before accepting any game-routed hook key:
        // - Ordinary desktop sessions (`!needs_bound_guard()`) run directly as in 20f6f5e.
        // - Game sessions verify worker slots (readiness first, then observations) and live
        //   foreground: Foreign cancels immediately, Unknown permits Esc only.
        if state.needs_bound_guard() && !state.guard_game_input(is_escape) {
            return;
        }
        let mods = Mods {
            ctrl: key.ctrl,
            shift: key.shift,
            alt: key.alt,
        };
        // The hook passes Ctrl itself through. Take the painted target before
        // syncing the modifier, and only on the first chord of this hold.
        state.key_from_hook = true;
        if key.ctrl
            && !key.ctrl_used
            && (!key.shift || key.vk == u16::from(b'C'))
            && state.image_key(key.vk)
        {
            state.hold_zone_shortcut();
        }
        state.on_ctrl(key.ctrl);
        state.on_key(key.vk, mods);
        state.key_from_hook = false;
        // The hook sees no key's end: each key says the size it left.
        state.sync_uia(true);
    }

    /// Closes the overlay as cancelled, as Esc does, when it is open: the session locked,
    /// the PC sleeps, the display changed... (see [`CloseReason`]). Logs `reason` once.
    /// Afterwards [`Overlay::take_result`] gives [`OverlayResult::Cancelled`].
    pub fn cancel(&mut self, reason: CloseReason) {
        if let Ok(mut state) = self.state.try_borrow_mut() {
            state.cancel(reason);
        }
    }

    /// How the overlay ended, with the frozen screen to read the region from, once; `None`
    /// while it is open or after the result was taken.
    pub fn take_result(&mut self) -> Option<(OverlayResult, Frozen)> {
        self.finish_copy_exit();
        self.take_delivery()
            .map(|(result, source)| (result, source.frozen))
    }

    /// Like [`Self::take_result`], keeping any readback the exit already started.
    pub(crate) fn take_delivery(&mut self) -> Option<(OverlayResult, CaptureSource)> {
        self.state.borrow_mut().result.take()
    }

    /// Whether the `Copy` just taken was finished because something other than the user
    /// closed the overlay ([`CloseReason::finishes_drawing`]); once.
    pub(crate) fn take_closed_copy(&mut self) -> bool {
        std::mem::take(&mut self.state.borrow_mut().closed_copy)
    }

    /// True when the most recently closed overlay session's background monitor scan finished
    /// and confirmed no window over the desktop had a capture-hiding display affinity.
    pub(crate) fn hidden_scan_was_clear(&self) -> bool {
        self.state.borrow().last_hidden_scan_clear
    }

    /// The colour picker's "Copy on click" and its format, from the settings: the next
    /// picker starts with them.
    pub fn set_picker_options(&mut self, copy_on_click: bool, format: PickerCopyFormat) {
        let mut s = self.state.borrow_mut();
        s.picker_copy_on_click = copy_on_click;
        s.picker_copy_format = format;
    }

    /// The capture bar's Snip and Record switch for the next capture: shown with
    /// `available` (`[recording] enabled`), and the overlay opening on its Record side with
    /// `record` (Win+Shift+R, Record, `facet.exe record`).
    pub fn set_video(&mut self, available: bool, record: bool) {
        let mut s = self.state.borrow_mut();
        s.video_available = available;
        s.video_next = available && record;
    }

    /// The Start bar's sound switches for the next capture, from the settings
    /// (`[recording] system_sound`, `microphone`).
    pub fn set_record_sound(&mut self, system_sound: bool, microphone: bool) {
        self.state.borrow_mut().record_sound = (system_sound, microphone);
    }

    /// Whether the next recording counts down (`[recording] countdown`): the overlay then
    /// fades out after Start, else it hides at once ([`State::start_recording`]).
    pub fn set_record_countdown(&mut self, countdown: bool) {
        self.state.borrow_mut().record_fades = countdown;
    }

    /// The magnifier while selecting, from the settings (`[screenshots]
    /// selection_magnifier`), for the next capture: off, while Ctrl is held, or when the
    /// pointer slows down.
    pub fn set_selection_magnifier(&mut self, mode: MagnifierMode) {
        self.state.borrow_mut().selection_magnifier = mode;
    }

    /// Combined capture mode, from the settings (`[screenshots] unified_overlay`), for the
    /// next capture: keeps a screenshot selection standing with its toolbar and "Start
    /// recording" even when Quick mark-up is off.
    pub fn set_unified_overlay(&mut self, enabled: bool) {
        self.state.borrow_mut().unified_overlay = enabled;
    }

    /// Whether selection edges snap magnetically to nearby window and high-contrast image
    /// borders (`[screenshots] magnetic_edges`), for the next capture. Off by default.
    pub fn set_magnetic_edges(&mut self, enabled: bool) {
        self.state.borrow_mut().magnetic_edges = enabled;
    }

    /// What a hover in Rectangle mode lights and a click takes (`[screenshots]
    /// rectangle_zones`), for the next capture.
    pub fn set_rectangle_zones(&mut self, zones: RectangleZones) {
        self.state.borrow_mut().rectangle_zones = zones;
    }

    /// When a zone lights in Rectangle mode (`[screenshots] zones_light`), for the next
    /// capture.
    pub fn set_zones_light(&mut self, light: ZonesLight) {
        self.state.borrow_mut().zones_light = light;
    }

    /// Pin to screen (`[screenshots] pins`), for the next capture: off, Quick markup has no
    /// Pin button and Ctrl+T does nothing.
    pub fn set_pins(&mut self, on: bool) {
        self.state.borrow_mut().pins = on;
    }

    /// Where Rectangle mode's zones come from: Core starts one [`snip_capture::ZoneSource`]
    /// and keeps it for the overlay's life.
    pub(crate) fn set_zone_source(&mut self, source: Box<dyn ZoneProvider>) {
        self.state.borrow_mut().zone_source = Some(source);
    }

    /// The key press of a capture that may show zones, before the freeze: the zone
    /// source lists the top-level windows now ([`ZoneProvider::windows_ahead`]). Never
    /// waits; nothing while the overlay is open.
    pub(crate) fn zone_windows_ahead(&self) {
        let mut state = self.state.borrow_mut();
        if state.session.is_some() {
            return;
        }
        if let Some(zones) = state.zone_source.as_mut() {
            zones.windows_ahead();
        }
    }

    /// The capture asked for at the key press opens no overlay after all (an instant game
    /// recording, a failed freeze): the window list of [`Overlay::zone_windows_ahead`] is
    /// dropped, so no later capture takes it as its own. Nothing while the overlay is open.
    pub(crate) fn drop_zone_windows_ahead(&self) {
        let mut state = self.state.borrow_mut();
        if state.session.is_some() {
            return;
        }
        if let Some(zones) = state.zone_source.as_mut() {
            zones.drop_ahead();
        }
    }

    /// Whether a zone source was given ([`Overlay::set_zone_source`]).
    pub(crate) fn has_zone_source(&self) -> bool {
        self.state.borrow().zone_source.is_some()
    }

    /// How many times the hint about the wheel over zones has shown, from the settings
    /// (`[screenshots] zones_hint_shown`).
    pub fn set_zones_hint_shown(&mut self, times: u8) {
        self.state.borrow_mut().zones_hint_shown = times;
    }

    /// That hint's count, when it changed since the last call (it showed, or the wheel
    /// stepped a level): for Core to write to the settings.
    pub fn take_zones_hint_change(&mut self) -> Option<u8> {
        self.state.borrow_mut().zones_hint_changed.take()
    }

    /// Whether Ctrl's lens slows the pointer to a quarter, from the settings
    /// (`[screenshots] magnifier_slow_pointer`), for the next capture.
    pub fn set_magnifier_slow_pointer(&mut self, on: bool) {
        self.state.borrow_mut().magnifier_slow_pointer = on;
    }

    /// How many times the hint about Ctrl has shown, from the settings (`[screenshots]
    /// magnifier_hint_shown`).
    pub fn set_magnifier_hint_shown(&mut self, times: u8) {
        self.state.borrow_mut().magnifier_hint_shown = times;
    }

    /// The hint's count, when it changed since the last call (it showed, or Ctrl showed the
    /// lens): for Core to write to the settings.
    pub fn take_magnifier_hint_change(&mut self) -> Option<u8> {
        self.state.borrow_mut().magnifier_hint_changed.take()
    }

    /// Text recognition, from the settings (`[text] enabled`): with `enabled` the next
    /// capture's capture bar has "Text extractor" and its toolbar has "Scan text"; without
    /// it the text tools are hidden and no scan starts. Recognition results go to `sink`,
    /// for Core to hand to [`Overlay::text_done`].
    pub fn set_text(&mut self, enabled: bool, sink: TextSink) {
        let mut s = self.state.borrow_mut();
        s.text.set_enabled(enabled);
        s.text_sink = Some(sink);
    }

    /// Whether solid lines over a word hide it in a copy, from the settings (`[text]
    /// pen_hides_words`).
    pub fn set_pen_hides(&mut self, on: bool) {
        let mut s = self.state.borrow_mut();
        s.text.set_pen_hides(on);
        if s.session.is_some() && !s.text.qr().is_empty() {
            s.redraw();
        }
    }

    /// The Text extractor's switches, from the settings (`[text] extractor_auto_copy`,
    /// `extractor_remove_line_breaks`), used when Text extractor is opened from the capture
    /// bar.
    pub fn set_extractor_options(&mut self, options: ExtractorOptions) {
        self.state.borrow_mut().extractor_options = options;
    }

    /// The keys that open the capture bar's tools from anywhere, from the settings
    /// (`[shortcuts]`): the next capture's bar shows them.
    pub fn set_tool_keys(&mut self, keys: ToolKeys) {
        let mut s = self.state.borrow_mut();
        if *s.tool_keys != keys {
            s.tool_keys = Arc::new(keys);
        }
    }

    /// A recognition's result, delivered through the sink of [`Overlay::set_text`]: kept
    /// only when it belongs to the scan still running.
    pub fn text_done(&mut self, done: snip_ocr::Done) {
        if let Ok(mut state) = self.state.try_borrow_mut() {
            state.text_done(done);
        }
    }

    /// Takes a text copy's answer and any pixels ready for the recogniser,
    /// without waiting for the clipboard or the graphics card.
    pub(crate) fn poll_text(&mut self) {
        if let Ok(mut state) = self.state.try_borrow_mut() {
            state.poll_text_copy();
            state.poll_scan();
        }
    }

    /// Whether a scan's pixels are on their way back ([`Overlay::poll_text`] takes them).
    pub(crate) fn text_reading(&self) -> bool {
        self.state
            .try_borrow()
            .is_ok_and(|s| s.session.as_ref().is_some_and(|s| s.scan.reading.is_some()))
    }

    /// The tool memory Core shares with the editors: the next capture starts with the tool
    /// it gives, and tools chosen on the toolbar are remembered in it.
    pub fn set_tool_memory(&mut self, memory: &ToolMemory) {
        self.state.borrow_mut().tools = memory.clone();
    }

    /// The "Copy on click" toggle's new state when it changed on the picker's bar since the
    /// last call, for Core to write to the settings.
    pub fn take_copy_on_click_change(&mut self) -> Option<bool> {
        self.state.borrow_mut().copy_on_click_changed.take()
    }

    /// The mode and the Quick markup state when the overlay last closed, for Core to
    /// remember.
    pub fn last_choices(&self) -> Option<(Mode, bool)> {
        self.state.borrow().last_choices
    }

    /// Makes the windows again for `layout`. Closes the overlay first, as
    /// cancelled, if it is open.
    pub fn rebuild(&mut self, layout: &Layout) -> Result<(), WinError> {
        let ptr = self.state_ptr();
        self.state.borrow_mut().rebuild(layout.clone(), ptr)
    }

    /// The monitors the windows are made for.
    pub fn layout(&self) -> Layout {
        self.state.borrow().layout.clone()
    }

    /// Does once, ahead of the first capture, what that capture's show would otherwise do
    /// cold (the first overlay after Core starts showed in 18 to 62 ms, later ones in 7 to
    /// 12, measured 2026-11-26): the queries a show makes. The windows are not shown: a
    /// window shown and hidden unseen (never activated) left other programs' pop-ups unable
    /// to open until snip ended (Windows Terminal's new-tab menu and right-click paste, File
    /// Explorer's address bar), and the first capture opens as fast without it.
    pub fn warm_up(&mut self) -> WarmedUp {
        self.state.borrow_mut().warm_up()
    }

    /// Whether the windows are retired: closed and hidden, but left out of captures for a
    /// pointer-free picture that was still pending. They are never set back to `WDA_NONE`
    /// (after that, other programs' pop-ups stopped opening): Core makes them
    /// again with [`Overlay::rebuild`] when idle. Until then a capture still opens on them,
    /// out of other programs' screen recordings.
    pub fn retired(&self) -> bool {
        self.state
            .try_borrow()
            .is_ok_and(|s| s.capture_excluded && s.session.is_none() && s.exit.is_none())
    }

    /// True once after the windows were retired ([`Overlay::retired`]), for Core to
    /// schedule their replacement.
    pub fn take_retired(&mut self) -> bool {
        std::mem::take(&mut self.state.borrow_mut().retire_noted)
    }

    /// Where the last show spent its time.
    #[cfg(test)]
    pub(crate) fn show_steps(&self) -> Option<ShowSteps> {
        self.state.borrow().show_steps
    }

    /// The Direct3D device to freeze the screen with. After a graphics reset, the shared
    /// renderer's device (unless an editor made it already) and the windows are made again
    /// first, so the device changes: ask before every freeze.
    pub fn device(&mut self) -> Result<ID3D11Device, WinError> {
        let ptr = self.state_ptr();
        let mut state = self.state.borrow_mut();
        if state.renderer.device_lost() || state.built_on != state.renderer.generation() {
            crate::app::rebuilding_device();
            state.renderer.recover_if_lost()?;
        }
        if state.built_on != state.renderer.generation() {
            let layout = state.layout.clone();
            state.rebuild(layout, ptr)?;
        }
        Ok(state.renderer.device())
    }

    /// The renderer, to make other windows' targets with, such as the corner preview's.
    /// Call [`Overlay::device`] first after a possible graphics reset.
    pub fn renderer(&self) -> Ref<'_, Renderer> {
        Ref::map(self.state.borrow(), |s| s.renderer.as_ref())
    }

    /// Replaces the check of the input desktop (`snip_win::desktop_is_interactive`): for
    /// tests of the lock-screen case.
    pub fn set_desktop_check(&mut self, check: fn() -> bool) {
        self.state.borrow_mut().desktop_check = check;
    }

    /// The window handles, one per monitor in layout order.
    pub fn window_handles(&self) -> Vec<isize> {
        let state = self.state.borrow();
        state.windows.iter().map(|w| w.hwnd.0 as isize).collect()
    }

    /// The size of window `index`'s swap chain.
    pub fn window_size(&self, index: usize) -> Option<Size> {
        self.state
            .borrow()
            .windows
            .get(index)
            .map(|w| w.pacer().size())
    }

    /// While an animation runs, the handles to wait on for the next frame, one per window
    /// that still needs frames; `None` when nothing moves. Wait on them together with the
    /// message queue, then call [`Overlay::on_frame`]. Valid until the next message is
    /// handled.
    ///
    /// The dim's fades take no frames: the compositor runs them, and a window timer ends
    /// them (the windows hide after the exit's).
    ///
    /// Each window waits for its swap chain's signal, during a drag too: input never takes
    /// it then ([`present_decision`]), and input presents at once on a window whose signal was
    /// taken with no frame since. Such a window, when an animation still needs a frame,
    /// waits for the compositor's next frame (the signal would not come).
    ///
    /// During a drag, a window whose late-latched frame waits for its time is woken by the
    /// latch timer instead ([`late_latch`]).
    ///
    /// While a drag whose frames read the pointer is held ([`State::catches_up`]), every
    /// window waits for its next frame (its signal, or the compositor's clock once that is
    /// taken) even when no move message came: the frame reads the pointer then and shows it
    /// if it moved, so under load the frames no longer wait for late messages. An unmoved pointer presents nothing.
    pub fn frame_waits(&self) -> Option<Vec<HANDLE>> {
        let mut waits = Vec::new();
        self.push_frame_waits(&mut waits).then_some(waits)
    }

    /// Releases pooled backdrop surfaces kept across warm captures, and the last session's
    /// zones, once the renderer goes idle.
    pub fn trim_idle(&self) {
        let mut state = self.state.borrow_mut();
        state.prepared_bar = None;
        for w in &mut state.windows {
            w.backdrop.trim_idle();
            commit_idle_releases(
                [
                    w.line_release(),
                    w.selection_line_release(),
                    w.underlay_release(),
                    w.hint_release(),
                ],
                || w.stack.commit(),
            );
        }
        if let Some(zones) = state.zone_source.as_mut() {
            zones.trim_idle();
        }
    }

    /// Appends unique frame wait handles for this overlay into `waits`, returning `true` when
    /// the overlay wants frame turns (even if `waits` receives no handles, e.g. unpaced
    /// targets). Lets the main loop reuse one `Vec<HANDLE>` across 240 Hz frames.
    pub(crate) fn push_frame_waits(&self, waits: &mut Vec<HANDLE>) -> bool {
        let state = self.state.borrow();
        // The lens's next moment comes in the same wait, whatever else animates (with
        // nothing, [`Overlay::lens_clock`] has the loop's wait take it).
        if let Some(h) = state.lens_clock_wait() {
            waits.push(h);
        }
        let latch_active = state.latch_active();
        let hover_latches = state.hover_latches();
        let watching = state.watching();
        let frame_driven = state.frame_driven();
        let polling = state.catches_up();
        if !state.animating() && !watching && !polling {
            return false;
        }
        let mut latched = false;
        let mut need_clock = watching;
        for w in &state.windows {
            // Cooldown latches stay in `frame_waits()` independently of `latch_active`
            // (hover/drag latching) so releasing into Quick markup inside a cooldown still
            // wakes the loop when the cooldown expires.
            let cooldown_held = w
                .latch
                .is_some_and(|l| !l.due && l.kind == LatchKind::Cooldown && w.stale);
            let hover_held = latch_active
                && w.latch
                    .is_some_and(|l| !l.due && l.kind == LatchKind::Hover);
            let hover_check = hover_latches && w.hover_check.is_some();
            let held = cooldown_held || hover_held;
            latched |= held || hover_check;
            let needs = !held && (w.stale || polling);
            if !needs {
                continue;
            }
            // A signal taken with no frame since will not come again until one is presented,
            // and a window animating only DirectComposition layers (zone-line flight / light
            // cover) needs no marks swap-chain present: pace both on the compositor clock so
            // they never stall behind the marks swap chain under GPU load.
            if w.signal_taken || (!frame_driven && !w.marks_waiting) {
                need_clock = true;
            } else if let Some(h) = w.pacer().frame_waitable()
                && !waits.contains(&h)
            {
                // A wait may not list a handle twice.
                waits.push(h);
            }
        }
        if latched
            && let Some(timer) = &state.latch.timer
            && !waits.contains(&timer.handle())
        {
            waits.push(timer.handle());
        }
        if need_clock
            && let Some(&h) = snip_render::window::transient::request_frame().first()
            && !waits.contains(&h)
        {
            waits.push(h);
        }
        true
    }

    /// The lens's clock while it is set ([`State::arm_lens_timer`]): a wait of the loop
    /// with nothing animating waits on it beside the messages, and calls
    /// [`Overlay::on_lens_clock`] when it signals. `None` while nothing is due.
    pub(crate) fn lens_clock(&self) -> Option<HANDLE> {
        self.state.try_borrow().ok()?.lens_clock_wait()
    }

    /// The loop's wait took the lens's clock signal ([`Overlay::lens_clock`]).
    pub(crate) fn on_lens_clock(&mut self) {
        self.state.borrow_mut().on_lens_clock(Instant::now());
    }

    /// Paints the next animation frame of each window that can show one: the window whose
    /// handle from [`Overlay::frame_waits`] signalled (the wait took that signal), and any
    /// other already ready. With `None` (the wait timed out), still only those that can take
    /// a frame without blocking. The fade out ends by a window timer once its time is over,
    /// even if a display never took its frame.
    pub fn on_frame(&mut self, signalled: Option<HANDLE>) {
        self.state.borrow_mut().on_frame(signalled);
    }

    /// [`Overlay::on_frame`], told how the loop's turn came (`turn`): for the breakdown of
    /// a drag's late frames in its log.
    pub(crate) fn on_frame_timed(&mut self, signalled: Option<HANDLE>, turn: FrameTurn) {
        let mut state = self.state.borrow_mut();
        state.turn = Some(turn);
        state.on_frame(signalled);
        state.turn = None;
    }

    /// Whether the overlay's frames follow a drag that catches the pointer up at its frame
    /// ([`State::catches_up`]): a turn of the loop woken by a frame signal then paints them
    /// before it handles the messages ([`paints_first`]).
    pub(crate) fn catches_up(&self) -> bool {
        self.state.try_borrow().is_ok_and(|s| s.catches_up())
    }

    /// Whether Window mode (or the colour picker) is actively watching the live pointer at
    /// each frame signal ([`State::watching`]): painting first on frame signals lets
    /// [`State::watch_pointer`] sample `GetCursorPos` and present before queued `WM_MOUSEMOVE`
    /// backlog drains.
    pub(crate) fn watching(&self) -> bool {
        self.state.try_borrow().is_ok_and(|s| s.watching())
    }

    /// Whether a turn of the loop woken by a frame signal paints the entrance's frame
    /// before the messages waiting ([`State::entrance_paints_first`]).
    pub(crate) fn entrance_paints_first(&self) -> bool {
        self.state
            .try_borrow()
            .is_ok_and(|s| s.entrance_paints_first())
    }
}

/// Whether input (keys, buttons, moves, raw input) waits in this thread's queue: the high
/// word of `GetQueueStatus` (the types in the queue now). The loop's waits use
/// `MWMO_INPUTAVAILABLE`, so the "new input" state this call clears changes none of them.
/// The window with the keyboard focus on this thread, 0 for none.
fn focus_now() -> isize {
    // SAFETY: a plain query of this thread's focus.
    unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetFocus() }.0 as isize
}

/// Gives the keyboard focus to `hwnd`, a window of this thread.
fn set_focus(hwnd: isize) {
    // SAFETY: a plain call; a window of another thread or a gone one makes it fail harmlessly.
    let _ = unsafe {
        windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(HWND(
            hwnd as *mut core::ffi::c_void,
        )))
    };
}

fn input_waiting() -> bool {
    // SAFETY: a plain query of this thread's queue.
    let status = unsafe { GetQueueStatus(QS_INPUT) };
    status >> 16 != 0
}

/// Whether a turn of the loop paints its frame before the messages waiting: when a handle
/// signalled (`signalled`; not on a timeout or for messages alone) while the overlay's
/// frames follow a drag (`dragging`). A drag's frame reads the pointer where it is then, so
/// the moves waiting add nothing to it; handled first, they only made it late (a long slow
/// drag's present gaps reached 6.4 to 6.8 ms at 240 Hz, measured 2026-11-23). The messages are
/// handled right after the frame: input waits behind one frame at most.
pub(crate) fn paints_first(signalled: bool, dragging: bool) -> bool {
    signalled && dragging
}

impl Drop for Overlay {
    fn drop(&mut self) {
        let mut state = self.state.borrow_mut();
        state.close();
        state.destroy_windows();
        // The next read back is not coming: what is kept for it would hold the device.
        snip_capture::release_staging_of(&state.renderer.device());
    }
}

/// The style of the overlay's windows: [`snip_win::COVER_STYLE`], a hidden caption, so a
/// focused overlay is never taken for a full-screen game and a variable-refresh display keeps
/// its rate; [`window_proc`] answers `WM_NCCALCSIZE` with
/// [`snip_win::hidden_caption`]. The test pattern's full-screen video window shares it.
const OVERLAY_STYLE: WINDOW_STYLE = snip_win::COVER_STYLE;

fn register_class() {
    // SAFETY: plain calls; the class's window procedure is a valid `extern "system"` function
    // and the strings are static. A second registration fails harmlessly.
    unsafe {
        let Ok(instance) = GetModuleHandleW(None) else {
            return;
        };
        // The arrow, as Snipping Tool's overlay shows. Without a class cursor, every
        // WM_SETCURSOR left to DefWindowProc (no session, or the state busy) kept the previous
        // program's shape, which may be none at all.
        let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(window_proc),
            hInstance: instance.into(),
            hCursor: cursor,
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&class);
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // Timed while an entrance is watched ([`crate::turn_watch`]), `DefWindowProcW` included.
    let entered = crate::turn_watch::proc_enters();
    // SAFETY: as in `handle_window_message`, which this only times.
    let result = unsafe { handle_window_message(hwnd, msg, wp, lp) };
    crate::turn_watch::proc_leaves(entered, msg, wp.0);
    result
}

/// [`window_proc`]'s work.
///
/// # Safety
///
/// Called only by the overlay's window procedure, on the thread that owns `hwnd`.
unsafe fn handle_window_message(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(lp) = crate::ime::focus(hwnd, msg, wp, lp) else {
        return LRESULT(0);
    };
    // SAFETY: GWLP_USERDATA is 0 or the pointer `Overlay` stored: its `RefCell<State>`, which
    // outlives the window (the pointer is cleared and the window destroyed before the state
    // is freed). All of this runs on the thread that owns the window and the state.
    unsafe {
        // The client area is the whole window (the caption and the frame of
        // [`OVERLAY_STYLE`] taken away). Answered before anything else: the first one comes
        // while the window is being made.
        if let Some(r) = snip_win::hidden_caption(msg) {
            return r;
        }
        // Shown without the focus (WS_EX_NOACTIVATE, set by `show`): a click must not
        // activate the window, also while the state is busy.
        if msg == WM_MOUSEACTIVATE
            && GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & WS_EX_NOACTIVATE.0 as isize != 0
        {
            return LRESULT(MA_NOACTIVATE as isize);
        }
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<State>;
        if let Some(cell) = ptr.as_ref()
            && let Ok(mut state) = cell.try_borrow_mut()
        {
            let result = state.handle(hwnd, msg, wp, lp);
            if let Some(s) = &state.session {
                crate::ime::sync(hwnd, &s.markup, msg, wp, || {
                    let origin = state
                        .windows
                        .iter()
                        .find(|w| w.hwnd == hwnd)
                        .map(|w| w.monitor.bounds)
                        .unwrap_or_default();
                    snip_render::ViewTransform {
                        scale: 1.,
                        offset: PointF {
                            x: -(origin.left as f32),
                            y: -(origin.top as f32),
                        },
                    }
                });
            }
            if let Some(result) = result {
                return result;
            }
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

fn window_at(p: Point) -> HWND {
    // SAFETY: a plain query.
    unsafe { WindowFromPoint(POINT { x: p.x, y: p.y }) }
}

pub(crate) fn cursor_pos() -> Option<Point> {
    let mut p = POINT::default();
    // SAFETY: `p` is a live local.
    unsafe { GetCursorPos(&mut p) }.ok()?;
    Some(Point { x: p.x, y: p.y })
}

/// Releases any active `ClipCursor` confinement rectangle.
fn release_cursor_clip() {
    // SAFETY: plain call; passing `None` frees any cursor clip rectangle.
    let _ = unsafe { ClipCursor(None) };
}

/// Sets `WS_EX_NOACTIVATE` and `WS_EX_TRANSPARENT` on `hwnd` in a single `GWL_EXSTYLE`
/// round-trip, skipping `SetWindowLongPtrW` entirely when the bits already match.
pub(super) fn set_ex_style(hwnd: HWND, no_activate: bool, click_through: bool) {
    // SAFETY: our own window, on its thread; plain values.
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let na = WS_EX_NOACTIVATE.0 as isize;
        let ct = WS_EX_TRANSPARENT.0 as isize;
        let mut wanted = style;
        if no_activate {
            wanted |= na;
        } else {
            wanted &= !na;
        }
        if click_through {
            wanted |= ct;
        } else {
            wanted &= !ct;
        }
        if wanted != style {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, wanted);
        }
    }
}

/// Gives `hwnd` the `WS_EX_NOACTIVATE` style, or takes it away: a window with it is not
/// activated by a click (with `WM_MOUSEACTIVATE` answered `MA_NOACTIVATE`).
pub(super) fn set_no_activate(hwnd: HWND, on: bool) {
    // SAFETY: our own window, on its thread; plain values.
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let flag = WS_EX_NOACTIVATE.0 as isize;
        let wanted = if on { style | flag } else { style & !flag };
        if wanted != style {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, wanted);
        }
    }
}

/// Restores foreground to `hwnd` when it is still a valid, non-minimised window.
pub(crate) fn restore_foreground_window(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    let target = HWND(hwnd as *mut core::ffi::c_void);
    // SAFETY: plain Win32 validity and foreground calls; invalid or vanished handles fail
    // harmlessly.
    unsafe {
        if IsWindow(Some(target)).as_bool() && !IsIconic(target).as_bool() {
            let _ = SetForegroundWindow(target);
        }
    }
}

/// `SetWindowPos` on `hwnd`, topmost over `at` with `flags`. True when it worked.
fn place_window(hwnd: HWND, at: Rect, flags: SET_WINDOW_POS_FLAGS) -> bool {
    // SAFETY: our own window, on its thread; plain values.
    unsafe {
        SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            at.left,
            at.top,
            at.right - at.left,
            at.bottom - at.top,
            flags,
        )
    }
    .is_ok()
}

/// Whether `hwnd` is shown (`IsWindowVisible`).
fn window_shown(hwnd: HWND) -> bool {
    // SAFETY: a plain query on our own window.
    unsafe { IsWindowVisible(hwnd) }.as_bool()
}

fn region_bounds(region: &Region) -> Rect {
    match region {
        Region::Rect(r) => *r,
        Region::Path(path) => path.bounds(),
    }
}

impl State {
    fn make_windows(&mut self, ptr: isize) -> Result<(), WinError> {
        // SAFETY: plain call.
        let instance = unsafe { GetModuleHandleW(None) }.map_err(win("GetModuleHandleW"))?;
        for monitor in self.layout.monitors().to_vec() {
            let b = monitor.bounds;
            // SAFETY: the class is registered with this module's instance; the strings are
            // static. The window is destroyed in `destroy_windows`.
            let hwnd = unsafe {
                CreateWindowExW(
                    // No redirection bitmap: the content is a DirectComposition visual.
                    WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP,
                    CLASS,
                    // What Narrator reads: Snipping Tool's name for its overlay pane.
                    w!("Snip capture window"),
                    OVERLAY_STYLE,
                    b.left,
                    b.top,
                    b.right - b.left,
                    b.bottom - b.top,
                    None,
                    None,
                    Some(instance.into()),
                    None,
                )
            }
            .map_err(win("CreateWindowExW"))?;
            // DirectComposition layers: `picture` is an opaque surface (`DXGI_ALPHA_MODE_IGNORE`,
            // painted before the window shows) so DWM occludes any full-screen VRR/MPO game swap
            // chain underneath and runs the display at its full rate; `marks` stays a premultiplied
            // composition swap chain so DWM keeps composing the monitor (an opaque swap chain
            // covering a monitor gets independent flip instead, where the compositor sleeps and
            // on some systems the pointer stops updating).
            let made = self
                .renderer
                .for_layered_window(hwnd.0 as isize, DIM_DARK_CENTER);
            let (picture, marks, stack) = match made {
                Ok(t) => t,
                Err(e) => {
                    // SAFETY: the window was made above and has no state pointer yet.
                    let _ = unsafe { DestroyWindow(hwnd) };
                    return Err(e);
                }
            };
            info!(multiply = stack.multiplies(), "overlay layers");
            let strip = hand_back::make_strip(&stack, b);
            // SAFETY: `ptr` points to the state that owns this window (see `window_proc`).
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr) };
            self.windows.push(Window {
                hwnd,
                monitor,
                picture,
                picture_shown: false,
                picture_part: None,
                picture_paints: 0,
                marks: Layer {
                    target: marks,
                    presented: None,
                    shown_key: None,
                },
                stack,
                image: None,
                backdrop: Backdrop::new(DIM_DARK_CENTER),
                stale: false,
                marks_waiting: false,
                fade: None,
                line: line::HighlightLine::new(),
                selection_line: selection_line::SelectionOutline::new(),
                underlay: underlay::OverlayUnderlay::new(),
                hint: hint::OverlayHint::new(),
                veiled: false,
                marks_clean: false,
                unveil_tries: 0,
                unveil_waited: Duration::ZERO,
                signal_taken: false,
                latch: None,
                hover_check: None,
                refresh_hz: None,
                took: None,
                presented_at: None,
                underlay_paced_at: None,
                idle_paced_at: None,
                immediate_cooldown_until: None,
                deferred: None,
                signal_seen: None,
                drawing_dirty: Vec::new(),
                vblank: VblankClock::default(),
                signal_qpc: None,
                guard_look: None,
                commit_pending: false,
                placed: Some(b),
                strip,
                strip_shown: false,
            });
        }
        self.built_on = self.renderer.generation();
        // The bars' acrylic: Direct2D prepares its effects on first use, once per blur size,
        // which would delay the first overlay on each monitor scale; and each window's
        // backdrop keeps the bars' shadows it makes. A failure here only loses that head
        // start; painting reports its own errors.
        let dark = snip_win::is_dark_mode();
        let warm_dim = dim_for_theme(dark);
        for w in &self.windows {
            let _ = w.stack.set_dim_theme(dark);
            w.backdrop.set_dim(warm_dim);
            let scale = w.monitor.scale_percent;
            if let Err(e) = warm_up(&self.renderer, scale, dark, &w.backdrop) {
                info!("overlay: acrylic warm-up at {scale} % failed: {e}");
            }
        }
        let mut scales: Vec<u32> = self
            .layout
            .monitors()
            .iter()
            .map(|m| m.scale_percent)
            .collect();
        scales.sort_unstable();
        scales.dedup();
        for scale in scales {
            for text in [START_OVER_HINT, START_OVER_AGAIN_HINT] {
                self.hint_width(text, None, scale);
            }
        }
        Ok(())
    }

    fn destroy_windows(&mut self) {
        self.prepared_bar = None;
        self.cancel_foreground_helper(true);
        self.restore_gate.cancel();
        self.cancelled_foreground.clear();
        self.end_slow_pointer();
        for w in self.windows.drain(..) {
            let Window {
                hwnd,
                picture,
                marks,
                stack,
                strip,
                ..
            } = w;
            drop(stack);
            if let Some(strip) = strip {
                // SAFETY: our own window, on its own thread; its composition target goes with
                // the last of this window's layers.
                let _ = unsafe { DestroyWindow(strip) };
            }
            drop(marks);
            drop(picture);
            self.uia.forget(hwnd);
            // Pins' chromes, the toast and the card it holds would go with it.
            owned::release_owned(hwnd, owned::is_lent);
            // SAFETY: our own window, on its own thread; the state pointer is cleared first so
            // no message reaches the state while it is destroyed.
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(hwnd);
            }
        }
        self.capture_excluded = false;
        self.system_look = None;
    }

    /// Whether a show over `layout` must make the windows first, cold: another layout,
    /// windows on a device lost since (an editor made the new one), or windows missing
    /// (a renewal that failed half-way). Retired windows ([`Overlay::retired`]) not made
    /// again yet are used as they are: a capture never waits for windows to be made.
    fn needs_windows(&self, layout: &Layout) -> bool {
        let (stale, missing) = self.windows_unfit(layout);
        if missing && !stale {
            info!(
                windows = self.windows.len(),
                monitors = self.layout.monitors().len(),
                "overlay: windows missing; made now, cold"
            );
        }
        if self.capture_excluded && !stale && !missing {
            info!(
                "overlay: the retired windows are not made again yet; this capture opens on \
                 them, left out of other programs' screen recordings"
            );
        }
        stale || missing
    }

    /// [`State::needs_windows`]' two reasons, without its log: the windows are stale, or
    /// missing.
    fn windows_unfit(&self, layout: &Layout) -> (bool, bool) {
        let stale = layout != &self.layout || self.built_on != self.renderer.generation();
        let missing = self.windows.len() != self.layout.monitors().len();
        (stale, missing)
    }

    fn rebuild(&mut self, layout: Layout, ptr: isize) -> Result<(), WinError> {
        self.cancel_by(Cancel::Broken("the windows are made again"));
        self.end_exit(false);
        self.destroy_windows();
        self.layout = layout;
        self.make_windows(ptr)
    }

    /// [`Overlay::warm_up`].
    fn warm_up(&mut self) -> WarmedUp {
        let started = Instant::now();
        // What a show asks Windows: the first UISettings costs 2.4 to 3.1 ms, the next ones
        // 1 µs (review A); MMCSS and the priorities are joined and left at once. Caching the
        // queried look keeps subsequent captures from repeating WinRT/registry/SPI queries
        // until a Windows broadcast invalidates it.
        let look = SystemLook::query();
        self.system_look = Some(look);
        for w in &mut self.windows {
            late_latch::warm_monitor_hz(&mut w.refresh_hz, || (self.monitor_hz)(w.hwnd));
        }
        hand_back::start();
        drop(snip_win::raise_priority());
        if let Some(p) = self.renderer.gpu_priority() {
            let _ = self.renderer.set_gpu_priority(p);
        }
        WarmedUp {
            queries_ms: snip_capture::ms(started.elapsed()),
        }
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "internal session initializer carrying frozen frame, mode, activation and options"
    )]
    fn show(
        &mut self,
        mut frozen: Frozen,
        windows: Vec<WindowInfo>,
        mode: Mode,
        quick_markup: bool,
        activation: Activation,
        extractor: Option<ExtractorOptions>,
        windows_deferred: bool,
    ) -> Result<(), WinError> {
        let started = Instant::now();
        self.show_steps = None;
        // A capture followed the prefix: its raise stays ([`Overlay::raise_ahead`]).
        self.raised_ahead.clear();
        let prepared = self.prepared_bar.take();
        // Cancel any queued or waiting foreground helper retries or restores from an earlier
        // session before reusing these HWNDs.
        self.pending_game_pointer = None;
        self.cancel_foreground_helper(true);
        self.restore_gate.cancel();
        self.exit_restore_pending = None;
        self.restore_revoked = false;
        self.next_session_id = self.next_session_id.wrapping_add(1).max(1);
        let session_id = self.next_session_id;
        self.current_session_id = session_id;
        self.session_restore_revoke.reset_for_new_session();
        let full_screen_app = self.full_screen_next.take();
        let full_screen_game = self.full_screen_game_next.take();
        let full_screen_open = self.full_screen_open_next.take();
        let zone_game = self.zone_game_next.take();
        let zone_log = self.zone_log_next.take().unwrap_or_default();
        // Record the live foreground window BEFORE showing our windows or calling
        // `take_foreground`, capturing an internal open-state proof inside `fg_tokens`.
        let pre_show =
            self.begin_pre_show_check(full_screen_open, full_screen_game, full_screen_app);
        if pre_show.cancelled_foreign {
            self.picker_next = false;
            self.video_next = false;
            if let Some(zones) = self.zone_source.as_mut() {
                zones.drop_ahead();
            }
            self.commit_cancelled(frozen);
            info!(
                "overlay: foreground switched to a foreign app during freeze; cancelling before show"
            );
            return Ok(());
        }
        // Opened by the colour picker's key: no dim, no entrance; the picker replaces the
        // capture bar before the first frame.
        let picker = std::mem::take(&mut self.picker_next) && extractor.is_none();
        // GetCursorPos, which tests replace: a test never depends on where the real pointer is.
        let cursor = (self.pointer_now)();
        let monitor = cursor
            .and_then(|p| self.layout.monitor_at(p))
            .or_else(|| self.layout.monitors().first())
            .cloned()
            .ok_or(failed("overlay: empty layout"))?;
        // The bar is on the monitor under the pointer.
        let video = extractor.is_none()
            && !picker
            && self.video_available
            && (self.video_next
                || (!self.unified_overlay && record::REMEMBER_RECORD_SIDE && self.video_last));
        let mode = if video {
            record::record_mode(mode)
        } else {
            mode
        };
        // In combined capture mode (`unified_overlay`), Win+Shift+R with remembered
        // `Mode::FullScreen` records the monitor under the pointer at once: commit internally
        // inside `fg_tokens` with the open-state `PreShowCheck` proof before showing any
        // overlay window or taking foreground. Over a full-screen game (or unverified game
        // check), requires a positive live foreground check confirming the bound game owns
        // foreground right now; fails closed (`Cancelled`) on null (`0`) or foreign.
        if video && self.unified_overlay && mode == Mode::FullScreen {
            let bound_foreground = pre_show.bound_foreground;
            let over_game = pre_show.over_game;
            let game_check_unverified = pre_show.game_check_unverified;
            let monitors: Vec<Rect> = self.layout.monitors().iter().map(|m| m.bounds).collect();
            let bounds = monitor
                .bounds
                .intersect(&self.layout.virtual_bounds())
                .unwrap_or(monitor.bounds);
            let selection = crate::record_flow::RecordSelection::Zone {
                zone: bounds,
                monitors,
            };
            if let Err(frozen) =
                self.commit_unopened_full_screen_record(pre_show, selection, frozen)
            {
                self.picker_next = false;
                self.video_next = false;
                if let Some(zones) = self.zone_source.as_mut() {
                    zones.drop_ahead();
                }
                self.commit_cancelled(frozen);
                info!(
                    bound = bound_foreground != 0,
                    over_game,
                    game_check_unverified,
                    "overlay: unified full-screen recording did not confirm game foreground; cancelling"
                );
            }
            return Ok(());
        }
        let fg_tokens::PreShowCheck {
            bound_foreground,
            over_game,
            game_check_unverified,
            full_screen_game,
            full_screen_app,
            previous_foreground,
            ..
        } = pre_show;
        self.await_clean(&mut frozen);
        bind_for_show(
            &mut self.windows,
            |w| &mut w.image,
            |w| {
                w.forget_frames();
                w.fade = None;
                let texture = frozen
                    .texture(w.monitor.id)
                    .ok_or(failed("overlay: no frozen picture for a monitor"))?;
                let image = self.renderer.texture_image(texture)?;
                w.backdrop.clear();
                Ok(image)
            },
            self.capture_excluded,
            &mut self.retire_noted,
        )?;
        // Captured here and logged after Frame 1 paints so synchronous file logging never
        // sits on the hotkey-to-first-frame critical path.
        let freeze_notes = frozen.notes();
        let bar = match extractor {
            Some(o) => extractor_bar(&monitor, o.auto_copy, o.remove_line_breaks, false, false),
            None if picker => color_picker_bar_for(
                &monitor,
                [0; 4],
                self.picker_format,
                self.picker_copy_on_click,
                false,
            ),
            None => {
                let available = self.video_available && !self.unified_overlay;
                let text = self.text.enabled();
                prepared
                    .filter(|_| {
                        !video
                            && !over_game
                            && !game_check_unverified
                            && full_screen_app.is_none()
                            && full_screen_game.is_none()
                    })
                    .and_then(|bar| bar.for_show(&monitor, mode, quick_markup, available, text))
                    .unwrap_or_else(|| {
                        capture_bar(&monitor, mode, quick_markup, available, video, text)
                    })
                    .with_tool_keys(&self.tool_keys, &monitor)
            }
        };
        let reach = dip_to_px(HANDLE_REACH_DIP, monitor.scale_percent);
        let look = *self.system_look.get_or_insert_with(SystemLook::query);
        let animating = self.animations_override.unwrap_or(look.animations);
        let dark = look.dark;
        let transparency = look.transparency_effects && !look.energy_saver;
        let now = Instant::now();
        let bar_window = self
            .windows
            .iter()
            .position(|w| w.monitor.id == monitor.id)
            .unwrap_or(0);
        // The overlay's frames should not wait behind a busy game: the UI thread, the
        // process and the device's GPU work go up while it is open.
        // Taken at the prefix when one led here, else now.
        let boosted_ahead = self.boost_ahead.is_some();
        let Boost {
            priority,
            gpu_priority_before,
            gpu_priority,
        } = match self.boost_ahead.take() {
            Some(boost) => boost,
            None => self.boost(),
        };
        let (process_raised, thread_raised) = priority.raised();
        // MMCSS: `true` with the thread's priority within the task raised, `false` without;
        // the error when the thread could not join the task.
        let mmcss = priority.mmcss();
        let log_open_diag = || {
            for (index, note) in freeze_notes.iter().enumerate() {
                let pointer = note.duplication_pointer;
                info!(
                    monitor = index,
                    method = ?note.method,
                    dda_pointer_updated = pointer.map(|p| p.updated),
                    dda_pointer_separate = pointer.map(|p| p.separate),
                    pointer_drawn_here = pointer.map(|p| p.drawn_here),
                    pointer_in_picture = note.pointer_in_picture(),
                    pointer_avoided = note.pointer_avoided(),
                    clean_pending = note.clean() == CleanPicture::Pending,
                    "overlay freeze"
                );
            }
            info!(
                ?activation,
                gpu_priority,
                boosted_ahead,
                process_raised,
                thread_raised,
                mmcss_task = snip_win::MMCSS_TASK,
                mmcss_high = mmcss.as_ref().ok().copied(),
                mmcss_error = mmcss.as_ref().err().map(|e| e.to_string()),
                "overlay priority"
            );
        };
        // Another program may have set the pointer's shape since the last session.
        self.cursor_set.set(None);
        self.cursor_fresh.set(false);
        self.shown_pointer = None;
        self.shown_pointer_ms = None;
        let session_mode = match extractor {
            Some(options) => SessionMode::Extractor {
                options,
                return_to_snip: None,
            },
            None if video => SessionMode::Record {
                instant_record: self.unified_overlay,
                saved_quick_markup: quick_markup,
            },
            None => SessionMode::Snip {
                quick_markup,
                unified_overlay: self.unified_overlay,
            },
        };
        let mut markup = Markup::new(self.layout.virtual_bounds(), self.markup_style);
        // The Text extractor has no tools: a press inside its area never draws.
        if !matches!(session_mode, SessionMode::Extractor { .. }) {
            markup.start_from(&self.tools);
        }
        markup.set_text_tools(text_tools_for(self.text.enabled()));
        markup.set_pins(self.pins);
        markup.set_record_action(session_mode.record_action(self.video_available, mode));
        markup.set_video(video);
        markup.set_record_sound(self.record_sound.0, self.record_sound.1);
        self.last_hidden_scan_clear = false;
        self.video_last = video;
        let magnetic = if self.magnetic_edges {
            MagneticState::for_windows(&windows, &self.layout, windows_deferred)
        } else {
            MagneticState::default()
        };
        // Never activate or take foreground for an unverified game hint (invalid/0 or Facet
        // handle): decline foreground acquisition until a verified game HWND is bound.
        let activation = if game_check_unverified {
            Activation::Unfocused
        } else {
            activation
        };
        let unfocused = activation == Activation::Unfocused;
        markup.enable_labels(!unfocused);
        let shell_before = (!unfocused && !self.test_mode && previous_foreground != 0)
            .then(|| snip_win::shell_surface_of(previous_foreground))
            .flatten();
        // When opening under a shell surface (Start, Search, Quick Settings), hold the dim
        // and capture bar back at Stage::Before until the live surface snaps away, so the
        // entire desktop including the frozen shell surface dims together instead of leaving
        // a bright cutout that pops dark.
        let defer_entrance = shell_before.is_some();
        let ctrl_at_open = (self.ctrl_now)();
        self.mouse_ctrl = ctrl_at_open;
        let monitor_hz = self.monitor_hz;
        let bar_refresh = self
            .windows
            .get_mut(bar_window)
            .and_then(|w| w.refresh_hz(monitor_hz))
            .filter(|hz| hz.is_finite() && *hz > 0.0)
            .map(|hz| Duration::from_secs_f64(1.0 / hz));
        let marks_lead = bar_refresh.map_or(Duration::from_micros(4_167), |d| {
            d.clamp(Duration::from_micros(2_000), Duration::from_micros(5_000))
        });
        let frame_period = bar_refresh.map_or(Duration::from_micros(4_167), |d| {
            d.clamp(Duration::from_micros(2_000), Duration::from_micros(16_667))
        });
        self.session = Some(Session {
            selection: Selection::new(mode, self.layout.clone(), windows, reach),
            screenshot_pointer: frozen.pointer_at(),
            frozen: Some(frozen),
            bar,
            markup,
            mode: session_mode,
            picker_dim: None,
            picker_leaving: None,
            tip: Tip::default(),
            access: AccessKeys::default(),
            lens: LensMotion::new(self.lens_zoom, animating),
            magnetic,
            zones: ZoneHover::opened(cursor).over_game(zone_game),
            zone_log,
            loupe_pace: loupe::Pace::default(),
            ctrl: loupe::CtrlHold::opened(ctrl_at_open, Instant::now()),
            nudged_until: None,
            lens_pointer: None,
            keyboard_corner: loupe::KeyCorner::default(),
            lens_timer: None,
            wheel_part: 0,
            ctrl_hint_shown: false,
            label_shown: Presence::shown_at_once(TIP, animating),
            hint: None,
            hint_leaving: None,
            crumb_glide: None,
            armed: false,
            feedback_at: None,
            start_over: None,
            scan: Scan::default(),
            extraction: Extraction::default(),
            toast: None,
            copied: CopiedCheck::default(),
            copying_text: None,
            notice: None,
            hidden: None,
            hidden_scan: None,
            hidden_scan_clear: false,
            copy_exit_pending: false,
            drag_read: None,
            banner_rx: None,
            banner_click: None,
            wheel_sink: None,
            fed_press: false,
            popup_open: false,
            hover_time: look.hover_time,
            focus: None,
            flyout_focus: None,
            press: None,
            markup_at: None,
            ink: None,
            bar_window,
            pacing: Some(FadeFrames::default()),
            drag: None,
            trace: FrameTrace::for_session(vblank_guard::qpc_freq()),
            highlight: DragFrames::default(),
            highlight_timing: HighlightTiming::default(),
            highlight_whole: 0,
            hover_latched: 0,
            highlight_shown: None,
            #[cfg(feature = "test-hooks")]
            copy_ignored: false,
            stage: if (animating || defer_entrance) && !picker {
                Stage::Before
            } else {
                Stage::Settled
            },
            animations: animating,
            motion: BarAnimations::new(animating),
            marks_motion: {
                let mut m = SelectionAnimations::new(animating);
                // The light fades with the line ([`snip_render::LightFade`]); on the screen
                // (2026-12-11, session 19) no later frame or latency than without.
                m.set_light_fade(true);
                // With warm snap: a highlight back while the last still fades flies on.
                m.set_fly_on(true);
                m
            },
            marks_lead,
            frame_period,
            #[cfg(test)]
            first_bar_paint_at: None,
            last_marks_at: None,
            flyout_looks: FlyoutLooks::new(animating),
            dark,
            accent: look.accent,
            transparency,
            activation,
            shown_over: 0,
            had_focus: false,
            _priority: priority,
            gpu_priority_before,
            shell: ShellCheck::Idle,
            shell_anim: None,
            windows_hidden: false,
            deferred_times: None,
            post_show_pending: false,
            handover: None,
            cursor_trap: (activation == Activation::Unfocused).then(cursor_trap::CursorTrap::new),
            last_pointer: cursor,
            windows_deferred,
            hug: None,
            card_trees: Vec::new(),
            captured_parts: None,
            card_picture: None,
            full_screen_app,
            full_screen_game,
            open_full_screen_app: (bound_foreground, over_game),
            restore_over_game: over_game,
            game_check_unverified,
            session_id,
            restore_allowed: true,
            clock_boost: None,
        });
        // The dim waits to rise, or is there at once when it does not. The marks (the
        // capture bar) are there at once, as Snipping Tool's bar: they do not
        // ride the dim's entrance, only its exit. Until a frame of this capture's is
        // presented on the shown window they are held at 0: the layer still holds the last
        // capture's frame, its selection and bars, which the window would show as it
        // appears ([`Window::veiled`]). `commit_pending` coalesces these property updates
        // with `paint_hidden()`'s single `Commit()` per window.
        if picker {
            self.open_picker_by_key(cursor);
        }
        let base_dim = dim_for_theme(dark);
        for w in &mut self.windows {
            w.stack.set_dim_theme(dark)?;
            w.stack.set_dim_size(w.monitor.bounds.size())?;
            w.backdrop.set_dim(base_dim);
            w.stack.set_dim(if animating || defer_entrance || picker {
                0.0
            } else {
                1.0
            })?;
            // Keep marks veiled at 0 until Frame 1 finishes drawing on the GPU and unveils
            // atomically with `fade_dim_begun`: setting marks to 1 before `SetWindowPos`
            // lets DWM latch the empty cleared buffer for one extra refresh (+3-4 ms).
            w.stack.set_marks(0.0)?;
            w.commit_pending = true;
            w.veiled = true;
            w.unveil_tries = 0;
            w.unveil_waited = Duration::ZERO;
        }
        // Before the windows appear only what a hidden window keeps is painted: the picture
        // into its surface, and the dim's bands. The marks layer, a flip-model swap chain,
        // shows nothing presented while its window is hidden: its first frame is painted once the windows are visible.
        self.paint_hidden()?;
        if let Some(s) = &mut self.session {
            s.pacing = animating.then(|| FadeFrames::shown_at(started));
            // What the thread does between the entrance's frames, for its log.
            if animating {
                crate::turn_watch::start();
            }
        }
        let focus_window = self
            .windows
            .iter()
            .find(|w| w.monitor.id == monitor.id)
            .or_else(|| self.windows.first())
            .map(|w| w.hwnd);
        let showing = Instant::now();
        // When opening over a shell surface while shortcut modifiers (Win/Ctrl/Alt) are still
        // held, keep the already-painted overlay windows hidden until the modifiers release
        // and Esc is about to go: showing the frozen Start/Search picture behind live Start
        // causes its translucent Acrylic backdrop to double-composite and brighten for the
        // entire key-hold duration.
        let mut deferred_show = false;
        if defer_entrance
            && snip_win::shortcut_modifiers_held()
            && let Some(target) = focus_window
        {
            // SAFETY: our own window; hidden windows still receive WM_TIMER.
            if unsafe { SetTimer(Some(target), SHELL_TIMER, shell::DISMISS_EVERY_MS, None) } != 0 {
                deferred_show = true;
                if let Some(s) = self.session.as_mut() {
                    s.activation = Activation::Unfocused;
                    s.markup.enable_labels(false);
                    s.shown_over = bound_foreground;
                    s.shell = ShellCheck::Pending {
                        target: target.0 as isize,
                    };
                    s.windows_hidden = true;
                    s.post_show_pending = true;
                }
                info!(
                    surface = shell_before.map(snip_win::ShellSurface::name),
                    "overlay: keeping windows hidden until shortcut modifiers release over shell surface"
                );
            }
        }
        let mut foreground_at = showing;
        let mut hold_entrance = deferred_show;
        // Focused with no shell surface in front: the first visible frame goes before the
        // foreground switch: nothing in that frame depends on the switch (the focus only
        // feeds the watch, the cursor clip and the shell surface's held entrance). Its
        // entrance can't be held then: only a shell surface holds it.
        let mut early = !deferred_show && !unfocused && shell_before.is_none();
        // What the first frame's selection made of the pointer, when learned before the
        // foreground switch but held until after it.
        let mut first_outcome = None;
        // When the first visible frame's work began and when it was presented.
        let mut painted_at = None;
        // When the foreground switch began, and whether the show had activated the overlay
        // and the switch went to the helper thread, for the log.
        let mut switch_at = showing;
        let (mut activated_in_show, mut fg_on_helper) = (false, false);
        let mut set_cursor_ms = 0.0;
        if !deferred_show {
            // Prime this thread's cursor shape while the overlay windows are still hidden and
            // before the helper foreground switch starts, so `SetCursor` runs ahead of
            // `SetWindowPos` and `foreground_on_helper` (suspected cause of 6 to 17 ms
            // `set_cursor_ms` spikes in logs). Once Windows hands the pointer to the overlay,
            // the thread queue already holds our shape, and `WM_SETCURSOR` updates it on
            // subsequent moves. Left until after the first frame where that decides the shape.
            if !self.first_frame_sets_shape(mode) {
                let cursor_at = Instant::now();
                let _ = self.set_cursor_at(cursor);
                set_cursor_ms = snip_capture::ms(cursor_at.elapsed());
            }
            let mut shell_anim = shell_before.and_then(|_| {
                snip_win::suppress_client_area_animation().map(ShellAnimHold::while_dismissing)
            });
            for w in &mut self.windows {
                set_ex_style(w.hwnd, unfocused, false);
                let b = w.monitor.bounds;
                let focus = !unfocused && Some(w.hwnd) == focus_window;
                let mut show_flags = show_flags(focus, early);
                if w.placed == Some(b) {
                    show_flags |= SWP_NOMOVE | SWP_NOSIZE;
                }
                if !self.test_mode {
                    // SAFETY: our own window.
                    unsafe {
                        SetWindowPos(
                            w.hwnd,
                            Some(HWND_TOPMOST),
                            b.left,
                            b.top,
                            b.right - b.left,
                            b.bottom - b.top,
                            show_flags,
                        )
                    }
                    .map_err(win("SetWindowPos"))?;
                    w.placed = Some(b);
                }
            }
            foreground_at = Instant::now();
            if early {
                let outcome = self.first_outcome(cursor, mode);
                if matches!(outcome, Outcome::None | Outcome::Redraw) {
                    let from = foreground_at;
                    let entering = Instant::now();
                    self.begin_entrance(now)?;
                    self.first_parts
                        .add(|p| &mut p.entrance_ms, entering.elapsed());
                    self.first_visible_frame(outcome, true)?;
                    painted_at = Some((from, Instant::now()));
                } else {
                    // An outcome that ends the session or starts something (Full screen
                    // with Quick markup off copies, in combined capture mode's Record it
                    // starts recording) waits for the foreground switch, as in the old
                    // order: ended before it, the session would never learn `shown_over`
                    // and `had_focus`, and the switch would hand the focus to the hidden
                    // overlay instead of giving it back to the program it opened over.
                    early = false;
                    first_outcome = Some(outcome);
                }
            }
            switch_at = Instant::now();
            let live_fg = (self.foreground)();
            // Single foreground guard post-show: if the user switched to a confirmed foreign
            // app while windows were showing, cancel immediately (revoking restore permission).
            if over_game
                && matches!(
                    self.bound_check_with(bound_foreground, live_fg),
                    BoundForeground::Foreign(_)
                )
            {
                self.cancel_foreign_loss();
                return Ok(());
            }
            activated_in_show = focus_window.is_some_and(|t| live_fg == t.0 as isize);
            // After an early frame (or whenever a full-screen game is in front) the switch
            // goes to the helper thread; its answer finishes it ([`State::on_foreground_done`]).
            // Never enqueue any helper or synchronous take while a game hint is unverified.
            let on_helper = !unfocused
                && !game_check_unverified
                && !activated_in_show
                && (early || over_game)
                && focus_window
                    .is_some_and(|t| self.foreground_on_helper(t, bound_foreground, over_game));
            fg_on_helper = on_helper;
            // Over a full-screen game (or unverified game hint), never call synchronous
            // `take_foreground` (`AttachThreadInput`) on the UI thread; only take focus
            // synchronously on the normal desktop when not routed through the helper.
            let sync_took_focus = if activated_in_show
                || on_helper
                || unfocused
                || over_game
                || game_check_unverified
            {
                false
            } else {
                focus_window.is_some_and(|hwnd| (self.take_foreground)(hwnd.0 as isize))
            };
            // Ordinary desktop opens (`!over_game && !game_check_unverified`) follow 20f6f5e:
            // `activated_in_show` or `sync_took_focus` sets `had_focus` and releases any clip
            // directly with zero extra `bound_check_with` / `owns_window` work. Unverified game
            // hints decline acquisition completely. Over a verified game, confirmation re-verifies
            // live ownership and keeps `had_focus = false` (hook Esc active) if it fails.
            let mut activated_confirm_fg = None;
            let had_focus = if !over_game && !game_check_unverified {
                let got = activated_in_show || sync_took_focus;
                if got {
                    if let Some(s) = self.session.as_mut() {
                        s.had_focus = true;
                    }
                    (self.free_clip)();
                }
                got
            } else if game_check_unverified {
                false
            } else if activated_in_show {
                let confirm_fg = (self.foreground)();
                activated_confirm_fg = Some(confirm_fg);
                self.confirm_foreground_ownership_with(confirm_fg, None)
            } else if sync_took_focus {
                focus_window.is_some_and(|hwnd| {
                    self.confirm_foreground_ownership_with(hwnd.0 as isize, None)
                })
            } else {
                false
            };
            let failed_game_enqueue = !had_focus && !on_helper && !unfocused && over_game;
            if let Some(s) = self.session.as_mut() {
                s.shown_over = bound_foreground;
                // Refused the foreground it asked for: a shell surface (Start...) may be up,
                // above the overlay. The timer's first tick looks, off the first frame's path.
                if !had_focus
                    && !on_helper
                    && !unfocused
                    && !over_game
                    && !self.test_mode
                    && let Some(target) = focus_window
                {
                    if arm_shell_check(s, target) {
                        s.shell_anim = shell_anim.take();
                        hold_entrance = defer_entrance;
                    }
                } else if let Some(mut hold) = shell_anim.take()
                    && let Some(target) = focus_window
                {
                    let settle_now = Instant::now();
                    hold.settle_from(settle_now);
                    let ms = hold.remaining_ms(settle_now).unwrap_or(1);
                    s.shell_anim = Some(hold);
                    // SAFETY: our own window; no callback, so WM_TIMER is posted to it.
                    if unsafe { SetTimer(Some(target), SHELL_TIMER, ms, None) } == 0 {
                        s.shell_anim = None;
                    } else {
                        info!(
                            surface = shell_before.map(snip_win::ShellSurface::name),
                            settle_ms = ms,
                            "overlay: suppressed client-area animations for direct shell-surface dismissal"
                        );
                    }
                }
            }
            if failed_game_enqueue {
                if activated_in_show {
                    // Ownership raced away between `live_fg` and confirmation: classify the
                    // exact sample that failed confirmation (cancel on Foreign, keep hook Esc
                    // on Unknown/Game).
                    let failed_fg = activated_confirm_fg.unwrap_or(live_fg);
                    if matches!(
                        self.bound_check_with(bound_foreground, failed_fg),
                        BoundForeground::Foreign(_)
                    ) {
                        self.cancel_foreign_loss();
                        return Ok(());
                    }
                } else {
                    warn!(
                        "overlay: could not enqueue game foreground switch on helper; falling back to hook keys"
                    );
                    self.fallback_to_unfocused();
                }
            }
        }
        // Now the dim rises (unless held at Stage::Before while a shell surface dismisses):
        // the next frames paint both layers, and the compositor fades the dim in as each
        // window has presented them ([`State::paint_windows`]).
        if !hold_entrance && !early {
            self.begin_entrance(now)?;
        }
        let foreground_done = Instant::now();
        if let Some(first) = self.windows.first() {
            // SAFETY: our own window; no callback, so WM_TIMER is posted to it. If it fails,
            // only the watch is missing; the system events still close the overlay.
            unsafe { SetTimer(Some(first.hwnd), WATCH_TIMER, WATCH_EVERY_MS, None) };
        }
        if !early {
            // A deferred show learns where the pointer is too; its frame comes later.
            let paint = self.session.is_some() && !deferred_show;
            let outcome = match first_outcome {
                Some(outcome) => outcome,
                None => self.first_outcome(cursor, mode),
            };
            self.first_visible_frame(outcome, paint)?;
            if paint {
                painted_at = Some((foreground_done, Instant::now()));
            }
        }
        if let (Some(_), false, Some((paint_from, presented))) =
            (&self.session, deferred_show, painted_at)
        {
            let present = self.presenting;
            let painted = presented.saturating_duration_since(paint_from);
            // The shape for where the pointer is by now, only when it differs from the one set:
            // it may have moved since the show began, and the first frame's selection may have
            // put a handle or a toolbar under it ([`State::first_frame_sets_shape`]).
            let fix_at = Instant::now();
            let final_cursor = (self.pointer_now)().or(cursor);
            if let Some(shape) = self.shape_at(final_cursor)
                && self.cursor_set.get() != Some(shape)
            {
                let _ = self.apply_cursor(shape);
            }
            set_cursor_ms += snip_capture::ms(fix_at.elapsed());
            let bars_at = Instant::now();
            // Its log line (two more pointer reads) waits for the posted bars message and
            // names the shape last applied.
            self.shown_pointer = Some(self.cursor_set.get());
            // Now the windows show: made ahead, the menu's first frame and the toolbar's do
            // not wait for their backdrops. In live sessions defer this via a posted message
            // so Frame 1 and any immediate pointer input are never held up by bar warm-up.
            self.schedule_prepare_bars();
            let ms =
                |from: Instant, to: Instant| snip_capture::ms(to.saturating_duration_since(from));
            let steps = ShowSteps {
                setup_ms: ms(started, showing),
                show_windows_ms: ms(showing, foreground_at),
                take_foreground_ms: ms(switch_at, foreground_done),
                paint_ms: snip_capture::ms(painted.saturating_sub(present)),
                present_ms: snip_capture::ms(present),
                unveil_wait_ms: snip_capture::ms(self.unveil_wait),
                unveil_pending: self.windows.iter().any(|w| w.veiled && w.unveil_tries > 0),
                parts: self.first_parts,
                bars_ms: snip_capture::ms(bars_at.elapsed()),
                total_ms: snip_capture::ms(started.elapsed()),
                first_frame_ms: ms(started, presented),
                first_frame_early: early,
                activated_in_show,
                foreground_on_helper: fg_on_helper,
            };
            // Where the key-to-overlay time goes once the freeze is in (review C): the
            // windows shown (with `set_cursor_ms` priming the thread cursor while hidden),
            // the foreground taken, then the first visible frame; after it, `bars_ms` posts
            // bar warm-up (the pointer's log line comes later, with its own `read_ms`).
            // Keep the summary stable for uselog. Expand substeps only when
            // this show used at least a full frame on a 120 Hz display.
            let rounded = |ms: f64| (ms * 10_000.0).round() / 10_000.0;
            let detail = |ms| (steps.total_ms >= 1000.0 / 120.0).then(|| rounded(ms));
            info!(
                setup_ms = rounded(steps.setup_ms),
                show_windows_ms = rounded(steps.show_windows_ms),
                take_foreground_ms = rounded(steps.take_foreground_ms),
                paint_ms = rounded(steps.paint_ms),
                present_ms = rounded(steps.present_ms),
                unveil_wait_ms = rounded(steps.unveil_wait_ms),
                unveil_pending = steps.unveil_pending,
                entrance_ms = detail(steps.parts.entrance_ms),
                begin_ms = detail(steps.parts.begin_ms),
                draw_ms = detail(steps.parts.draw_ms),
                finish_ms = detail(steps.parts.finish_ms),
                commit_ms = detail(steps.parts.commit_ms),
                outcome_ms = detail(steps.parts.outcome_ms),
                prepare_ms = detail(steps.parts.prepare_ms),
                mark_ms = detail(steps.parts.mark_ms),
                layers_ms = detail(steps.parts.layers_ms),
                fade_ms = detail(steps.parts.fade_ms),
                tail_ms = detail(steps.parts.tail_ms),
                bars_ms = rounded(steps.bars_ms),
                set_cursor_ms = rounded(set_cursor_ms),
                total_ms = rounded(steps.total_ms),
                first_frame_ms = rounded(steps.first_frame_ms),
                first_frame_early = steps.first_frame_early,
                activated_in_show = steps.activated_in_show,
                foreground_on_helper = steps.foreground_on_helper,
                ?activation,
                "overlay: shown, step by step"
            );
            self.show_steps = Some(steps);
            log_open_diag();
            // Raw input once the first frame is up: `RIDEV_INPUTSINK` while unfocused to
            // catch a foreground game pinning the cursor, otherwise foreground-only for the
            // slow pointer.
            let now_unfocused = self
                .session
                .as_ref()
                .is_some_and(|s| s.activation == Activation::Unfocused);
            if now_unfocused {
                self.start_cursor_trap_raw_input();
                self.sync_wheel_sink();
            } else {
                self.start_slow_pointer();
            }
            self.scan_hidden();
            self.boost_clock();
            self.watch_from_show(cursor, Instant::now());
        } else {
            log_open_diag();
        }
        Ok(())
    }

    /// The entrance starts (unless held at [`Stage::Before`] while a shell surface
    /// dismisses): the next frames paint both layers, and the compositor fades the dim in as
    /// each window has presented them ([`State::paint_windows`]). Without animations the dim
    /// is there at once.
    fn begin_entrance(&mut self, now: Instant) -> Result<(), WinError> {
        let mut snap_dim = false;
        if let Some(s) = self.session.as_mut()
            && s.stage == Stage::Before
        {
            if s.animations {
                s.stage = Stage::Entering { since: now };
            } else {
                s.stage = Stage::Settled;
                snap_dim = true;
            }
        }
        if snap_dim {
            for w in &mut self.windows {
                w.stack.set_dim(1.0)?;
                w.commit_pending = true;
            }
        }
        Ok(())
    }

    /// Before the first visible frame of a show: the selection learns where the pointer is
    /// (`cursor`; Window mode lights up the window under it, Full screen mode selects its
    /// monitor at once). The outcome goes to [`State::first_visible_frame`].
    fn first_outcome(&mut self, cursor: Option<Point>, mode: Mode) -> Outcome {
        self.presenting = Duration::ZERO;
        self.unveil_wait = Duration::ZERO;
        self.first_parts = FirstParts::default();
        let started = Instant::now();
        // `Outcome::Redraw` needs no extra `redraw()`: the first frame's paint paints it.
        let mut outcome = Outcome::Redraw;
        if let (Some(p), Some(s)) = (cursor, self.session.as_mut()) {
            outcome = s.selection.on_pointer(Pointer::Move(p));
            s.note_window_hover();
            if mode == Mode::FullScreen {
                outcome = s.selection.set_mode(Mode::FullScreen);
            }
        }
        self.first_parts
            .add(|p| &mut p.outcome_ms, started.elapsed());
        outcome
    }

    /// The first visible frame of a show: the selection's `outcome`
    /// ([`State::first_outcome`]) applies, and with `paint` the frame is painted and
    /// presented, its presents timed into [`State::presenting`] and [`State::unveil_wait`].
    fn first_visible_frame(&mut self, outcome: Outcome, paint: bool) -> Result<(), WinError> {
        if outcome != Outcome::Redraw {
            self.apply(outcome);
        }
        if paint && self.session.is_some() {
            self.paint()?;
        }
        Ok(())
    }

    /// Once the first frame is up, off this thread: whether another program's window over
    /// a monitor hides itself from screenshots, so the frozen picture shows what is behind
    /// it (or black) there ([`snip_win::hidden_window_over_any`], a few ms). The result
    /// comes back to the first window ([`WM_OVERLAY_HIDDEN`], [`State::take_hidden`]). Not
    /// for the Text extractor, nor in tests. Uses one lazy persistent worker thread, which
    /// first looks for another program's notification banner ([`arm_banner_click`]; for the
    /// Text extractor too).
    fn scan_hidden(&mut self) {
        let Some(first) = self.windows.first() else {
            return;
        };
        let Some(s) = &mut self.session else { return };
        let hidden = !s.is_extractor();
        if self.test_mode {
            return;
        }
        let Some(worker) = hidden_scan_worker() else {
            warn!("overlay: cannot scan for windows that hide themselves: worker unavailable");
            return;
        };
        let monitors: Vec<Rect> = self.layout.monitors().iter().map(|m| m.bounds).collect();
        let hwnd = first.hwnd.0 as isize;
        let tx = hidden.then(|| {
            let (tx, rx) = mpsc::channel();
            s.hidden_scan = Some(rx);
            tx
        });
        // Presses on another program's notification banner go to the overlay
        // ([`snip_win::BannerClick`]).
        let banner = {
            let (tx, rx) = mpsc::channel();
            s.banner_rx = Some(rx);
            Some(tx)
        };
        let job = HiddenScanJob {
            monitors,
            hwnd,
            tx,
            banner,
        };
        if worker.send(job).is_err() {
            warn!("overlay: cannot queue hidden-window scan");
            s.hidden_scan = None;
            s.banner_rx = None;
        }
    }

    /// The scan for windows that hide themselves is in ([`WM_OVERLAY_HIDDEN`]): the notice
    /// names the one found. A message for an overlay closed since finds no result.
    fn take_hidden(&mut self) {
        let Some(s) = &mut self.session else { return };
        let Some(Ok(found)) = s.hidden_scan.as_ref().map(mpsc::Receiver::try_recv) else {
            return;
        };
        s.hidden_scan = None;
        s.hidden_scan_clear = found.is_none();
        self.hidden_found(found);
    }

    /// The banner-click hook is in ([`WM_OVERLAY_BANNER`]): kept until the session ends. A
    /// message for an overlay closed since finds no hook.
    fn take_banner(&mut self) {
        let Some(s) = &mut self.session else { return };
        if let Some(Ok(click)) = s.banner_rx.as_ref().map(mpsc::Receiver::try_recv) {
            s.banner_rx = None;
            s.banner_click = Some(click);
        }
    }

    /// A press taken from the notification banner is under way and still the overlay's.
    fn fed_pressing(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|s| s.fed_press && s.press.is_some())
    }

    /// A main-button press at `p` landed on another program's notification banner, which
    /// never got it ([`WM_OVERLAY_FED_DOWN`]): the overlay takes it as its own
    /// `WM_LBUTTONDOWN`.
    fn on_fed_down(&mut self, hwnd: HWND, p: Point) {
        let Some(s) = &mut self.session else { return };
        if s.press.is_some() {
            return;
        }
        s.fed_press = true;
        s.handover = None;
        info!("overlay: a press on a notification banner came to the overlay");
        self.mouse_shift = key_down(VK_SHIFT.0);
        // SAFETY: our own window, on its thread.
        unsafe { SetCapture(hwnd) };
        self.on_down(p);
    }

    /// The pointer moved over the banner during a press taken from it
    /// ([`WM_OVERLAY_FED_MOVE`]): its latest point, as a move with the button held.
    fn on_fed_move(&mut self) {
        if self
            .session
            .as_ref()
            .is_some_and(|s| s.banner_click.is_none())
        {
            self.take_banner();
        }
        let Some(p) = self
            .session
            .as_ref()
            .and_then(|s| s.banner_click.as_ref())
            .and_then(snip_win::BannerClick::take_move)
        else {
            return;
        };
        if !self.fed_pressing() {
            return;
        }
        self.mouse_shift = key_down(VK_SHIFT.0);
        self.on_move_with_ctrl(p, true, None);
    }

    /// The release of a press taken from the banner, at `p` ([`WM_OVERLAY_FED_UP`]): as the
    /// overlay's own `WM_LBUTTONUP`.
    fn on_fed_up(&mut self, p: Point) {
        let Some(s) = &mut self.session else { return };
        if !std::mem::take(&mut s.fed_press) {
            return;
        }
        self.mouse_shift = key_down(VK_SHIFT.0);
        self.on_up(p);
        // SAFETY: plain call; releasing a capture we do not hold does nothing.
        unsafe {
            let _ = ReleaseCapture();
        }
    }

    /// Populates deferred magnetic window rectangles once, skipping window-title queries.
    fn ensure_magnetic_rects(&mut self) {
        if self.magnetic_edges
            && let Some(s) = &mut self.session
        {
            s.magnetic
                .ensure_window_rects(&self.layout, self.test_mode, self.snapshot_windows);
        }
    }

    /// What the scan for windows that hide themselves `found`: the notice under the capture
    /// bar names it from the next frame, coming in as a toast does.
    pub(super) fn hidden_found(&mut self, found: Option<snip_win::HiddenWindow>) {
        let Some(found) = found else { return };
        let Some(s) = &mut self.session else { return };
        let black = found.hides == snip_win::Hides::Black;
        warn!(
            pid = found.pid,
            black, "overlay: a window over the screen hides itself from screenshots"
        );
        let name = snip_render::hidden_window_name(&found.name, found.titled);
        s.hidden = Some(extractor::NoticeSays::hidden(
            snip_render::hides_itself_line(&name, black),
        ));
        self.redraw();
    }

    /// Before `frozen` shows, when a monitor's pointer-free picture is still being captured
    /// from the live screen ([`Frozen::clean_pending`]): the windows are left out of
    /// captures, so that capture does not hold them, and the worker tells the first window
    /// when the picture is in ([`State::take_clean`]). Where they cannot be left out, the
    /// picture is waited for before anything shows, as when the freeze waited for it.
    /// Once left out, the windows stay so until they are retired ([`State::hide`]).
    fn await_clean(&mut self, frozen: &mut Frozen) {
        if !frozen.clean_pending() {
            return;
        }
        if !self.exclude_from_capture() {
            let started = Instant::now();
            frozen.settle();
            info!(
                ms = started.elapsed().as_secs_f64() * 1000.0,
                "overlay: the windows cannot be left out of captures; waited for the \
                 pointer-free picture"
            );
            return;
        }
        if let Some(first) = self.windows.first() {
            let hwnd = first.hwnd.0 as isize;
            frozen.notify_clean(move || {
                // SAFETY: posting to a window of this process is allowed from any thread;
                // to a window destroyed since, the call fails harmlessly.
                let _ = unsafe {
                    PostMessageW(
                        Some(HWND(hwnd as *mut core::ffi::c_void)),
                        WM_OVERLAY_CLEAN,
                        WPARAM(0),
                        LPARAM(0),
                    )
                };
            });
        }
    }

    /// Leaves every window out of captures (`WDA_EXCLUDEFROMCAPTURE`, Windows 10 2004 and
    /// later, so Windows 11 has it), for the rest of its life: it is never set back
    /// to `WDA_NONE` (after that, other programs' XAML pop-ups stopped opening
    /// until Facet ended), but retired once hidden ([`State::hide`]). False when a window
    /// refused; those that took it are retired all the same. False, touching nothing, with
    /// the demo switch on ([`State::show_chrome`]).
    fn exclude_from_capture(&mut self) -> bool {
        if self.show_chrome {
            return false;
        }
        let mut all = true;
        for w in &self.windows {
            let ok = snip_win::leave_out_of_captures_unless(w.hwnd, false);
            self.capture_excluded |= ok;
            all &= ok;
        }
        all
    }

    /// Check for clean pictures on [`WM_OVERLAY_CLEAN`] and on the watch timer.
    /// After a replacement, rebuild the image, bar backdrops and shadows, then repaint
    /// the monitor once. Windows stay out of captures until [`State::hide`].
    fn take_clean(&mut self) {
        self.swap_clean(None);
    }

    /// Wait for any monitor that can still change the colour being picked.
    /// Other monitors may still deliver pictures after this click.
    fn settle_clean(&mut self, sample: Rect) {
        let started = Instant::now();
        self.swap_clean(Some(sample));
        info!(
            ms = started.elapsed().as_secs_f64() * 1000.0,
            "overlay: waited for the pointer-free picture"
        );
    }

    /// Replace the first pictures with the replies in, waiting only for a pick.
    fn swap_clean(&mut self, wait_for: Option<Rect>) {
        let Some(s) = &mut self.session else { return };
        let Some(frozen) = &mut s.frozen else {
            return;
        };
        let request = if let Some(sample) = wait_for {
            CleanRequest::WaitIn(sample)
        } else {
            // An idle watch tick may pick up a reply, but only a blocked read
            // can give up on an empty slot.
            let needed = if let MagneticPixels::Waiting(bounds) = s.magnetic.pixels {
                Some(bounds)
            } else if matches!(s.scan.reading, Some(scan::ScanRead::Pending(_))) {
                s.scan.region.as_ref().map(region_bounds)
            } else {
                None
            };
            CleanRequest::Poll(needed)
        };
        let settled = frozen.refresh_display(request, |id, texture| {
            let Some(w) = self.windows.iter_mut().find(|w| w.monitor.id == id) else {
                return true;
            };
            match self.renderer.texture_image(texture) {
                Ok(image) => {
                    w.image = Some(image);
                    true
                }
                Err(e) => {
                    info!(
                        "overlay: cannot bind the pointer-free picture, keeping the surface: {e}"
                    );
                    false
                }
            }
        });
        if settled.is_empty() {
            return;
        }
        let mut restart = false;
        let redact = s.scan.shared.redact_when_ready;
        let mut replaced = false;
        // The colour picker reads the frozen screen itself, shown or not.
        let mut swapped_any = false;
        for (index, note) in frozen.notes().iter().enumerate() {
            if !settled.contains(&note.monitor) {
                continue;
            }
            let clean = note.clean();
            let swapped = matches!(clean, CleanPicture::Replaced(_));
            swapped_any |= swapped;
            if swapped {
                let monitor = frozen.layout().monitors()[index].bounds;
                let mut invalidate = |bounds| {
                    restart |=
                        invalidate_analysis(&mut s.magnetic, &mut s.scan, &mut self.text, bounds);
                };
                if let Some(snip_capture::CleanFit::Pointer(parts)) = note.clean_fit() {
                    for part in parts.into_iter().filter(|r| !r.is_empty()) {
                        invalidate(part.translate(monitor.left, monitor.top));
                    }
                } else {
                    invalidate(monitor);
                }
            }
            info!(
                monitor = index,
                method = ?note.method,
                clean_ms = clean.ms(),
                replaced = swapped,
                fit = ?note.clean_fit(),
                pointer_in_picture = note.pointer_in_picture(),
                "overlay clean picture"
            );
            if swapped
                && let Some(w) = self
                    .windows
                    .iter_mut()
                    .find(|w| w.monitor.id == note.monitor)
            {
                let part =
                    paint::clean_area(w.picture_shown, w.picture.is_surface(), note.clean_fit());
                w.backdrop.clear();
                w.forget_frames();
                w.picture_part = part;
                replaced = true;
            }
        }
        if restart {
            s.copying_text = None;
            s.markup.set_scanning(false);
            s.extraction.scan_ended(Instant::now(), s.animations);
            if s.is_extractor() {
                self.extract();
            } else if s.markup.scan_text_on() || redact {
                self.start_scan();
                if redact && let Some(s) = &mut self.session {
                    s.scan.shared.redact_when_ready = s.scan.reading.is_some();
                }
            }
        }
        self.poll_panels();
        if swapped_any && let Some(s) = self.session.as_mut() {
            // The magnifier stays where it is, showing the new pixels.
            let at = (self.pointer_now)().filter(|p| !over_capture_bar(s, *p));
            let (mode, frozen) = (&mut s.mode, s.frozen.as_ref());
            if let (SessionMode::Picker { picker, .. }, Some(frozen)) = (mode, frozen) {
                picker.reread(frozen, &self.layout, at);
                picker::show_live(s);
                if !replaced {
                    self.redraw();
                }
            }
        }
        if replaced {
            self.redraw();
            let pressed = self.session.as_ref().is_some_and(|s| s.press.is_some());
            if !pressed && let Err(e) = self.prepare_bars() {
                info!("overlay: preparing the bars failed: {e}");
            }
        }
    }

    /// Makes ahead, on the bar's monitor, what the menu's and the toolbar's first frames
    /// need ([`prepare_overlay_with`]). Paints nothing.
    /// A tool flyout is about to open (it shows, its opening has not started): what its
    /// frames need is made now, on each window it shows on, so the first frame of its
    /// opening comes without a hitch and the opening's clock starts after it.
    fn prepare_flyout(&mut self) {
        let Some(s) = &self.session else { return };
        if s.is_picker() || s.motion.flyout_open() {
            return;
        }
        let Some(f) = s.markup.flyout.as_ref() else {
            return;
        };
        for w in &mut self.windows {
            if w.monitor.bounds.intersect(&f.rect).is_none() {
                continue;
            }
            let Some(image) = &w.image else { continue };
            let view = OverlayView {
                selection: &s.selection,
                bar: &s.bar,
                strip: None,
                focus: None,
                monitor: w.monitor.bounds,
                dim: dim_for_theme(s.dark),
                size_label: None,
                dark: s.dark,
                accent: s.accent,
                motion: &Motion::SETTLED,
                backdrop: &w.backdrop,
                transparency: s.transparency,
                exiting: false,
                markup: MarkupView {
                    flyout: Some(f),
                    ..MarkupView::default()
                },
            };
            let origin = w.monitor.bounds;
            let prepared = w.marks.target.begin().and_then(|mut p| {
                p.translate(-origin.left as f32, -origin.top as f32, |p| {
                    prepare_flyout(p, image, &view);
                });
                p.finish()
            });
            if let Err(e) = prepared {
                warn!("overlay: cannot prepare the flyout: {e}");
            }
        }
    }

    fn prepare_bars(&mut self) -> Result<(), WinError> {
        let Some(s) = &self.session else {
            return Ok(());
        };
        // Share the per-window refresh-rate cache (`Window::refresh_hz`) with `State::show`
        // and `latch_window`: on ordinary desktop opens, reuse `bar_window`'s already-cached
        // rate with zero extra Win32 queries; over a full-screen game, ensure every output's
        // nominal rate is populated once before the first drag.
        if !self.test_mode {
            let freq = vblank_guard::qpc_freq();
            let monitor_hz = self.monitor_hz;
            if s.full_screen_game.is_some() {
                for w in &mut self.windows {
                    w.ensure_vblank_rate(freq, monitor_hz);
                }
            } else if let Some(w) = self.windows.get_mut(s.bar_window)
                && w.vblank.needs_rate()
                && let Some(hz) = w.refresh_hz
            {
                w.vblank.set_rate(hz, freq);
            }
        }
        let Some(w) = self.windows.get_mut(s.bar_window) else {
            return Ok(());
        };
        let Some(image) = &w.image else {
            return Ok(());
        };
        let picker_by_key = s.picker_by_key();
        let view = OverlayView {
            selection: &s.selection,
            bar: &s.bar,
            strip: None,
            focus: None,
            monitor: w.monitor.bounds,
            dim: if picker_by_key {
                0.0
            } else {
                dim_for_theme(s.dark)
            },
            size_label: None,
            dark: s.dark,
            accent: s.accent,
            motion: &Motion::SETTLED,
            backdrop: &w.backdrop,
            transparency: s.transparency,
            exiting: false,
            // The extractor's: its "no text" card's panel is made too.
            markup: MarkupView {
                extractor: s.is_extractor().then(snip_render::ExtractorView::default),
                ..MarkupView::default()
            },
        };
        let record = s
            .mode
            .record_action(self.video_available, s.selection.mode());
        let origin = w.monitor.bounds;
        let started = Instant::now();
        let mut p = w.marks.target.begin()?;
        p.translate(-origin.left as f32, -origin.top as f32, |p| {
            if picker_by_key {
                prepare_picker_overlay(p, image, &view);
            } else {
                prepare_overlay_with(p, image, &view, record);
            }
        });
        p.finish()?;
        let dark = s.dark;
        let dim = dim_for_theme(dark);
        let scale = s.bar.scale_percent;
        let bar_window = s.bar_window;
        // The line shows Window mode's window and Rectangle mode's zones, never in a mode or
        // a picker without them (it is made on its first use if the mode changes).
        let line_shows = !s.is_picker()
            && match s.selection.mode() {
                Mode::Window => true,
                Mode::Rectangle => self.rectangle_zones != RectangleZones::Off,
                _ => false,
            };
        let selection_line_shows = !s.is_picker() && s.selection.mode() == Mode::Rectangle;
        let selection_line_thin = s.is_extractor();
        let line_look = line::LineLook { scale, dim, dark };
        let nowhere = snip_geometry::RectF {
            left: 0.0,
            top: 0.0,
            right: 0.0,
            bottom: 0.0,
        };
        for (i, other) in self.windows.iter_mut().enumerate() {
            if other.image.is_none() {
                continue;
            }
            if line_shows {
                let _ = other.prepare_line(&self.renderer, line_look);
            }
            if selection_line_shows {
                let _ =
                    other.prepare_selection_line(&self.renderer, line_look, selection_line_thin);
            }
            let _ = other.prepare_hint_layer(&self.renderer);
            if i == bar_window {
                continue;
            }
            // One monitor that cannot draw now leaves the others' warm-up done.
            let warmed = other.marks.target.begin().and_then(|mut p| {
                p.clip(nowhere, |p| {
                    snip_render::prepare_hint(p, scale, dark, &other.backdrop);
                });
                p.finish()
            });
            if let Err(e) = warmed {
                warn!(window = i, "overlay hint shadow not prepared: {e}");
            }
        }
        if picker_by_key
            && self.windows.iter().any(|w| w.marks.presented.is_some())
            && let Some(s) = self.session.as_mut()
            && let (SessionMode::Picker { picker, .. }, Some(frozen)) =
                (&mut s.mode, s.frozen.as_ref())
            && picker.presented(frozen, &self.layout)
        {
            for w in &mut self.windows {
                w.stale = true;
            }
        }
        info!(
            ms = started.elapsed().as_secs_f64() * 1000.0,
            "overlay bars prepared"
        );
        Ok(())
    }

    /// Settle the active capture without disturbing shell handoffs or a pending exit.
    fn refresh_motion(&mut self, on: bool) {
        let Some(s) = &mut self.session else { return };
        if s.animations == on {
            return;
        }
        s.animations = on;
        s.motion.set_enabled(on);
        s.flyout_looks.set_enabled(on);
        s.label_shown.set_enabled(on);
        s.lens.set_enabled(on);
        s.marks_motion.set_enabled(on, Instant::now());
        if let SessionMode::Picker { picker, .. } = &mut s.mode {
            picker.set_enabled(on);
        }
        if !on {
            s.picker_leaving = None;
            s.magnetic.pulse_since = None;
            let dim = s.picker_dim.take().map(|fade| fade.to);
            let entering = matches!(s.stage, Stage::Entering { .. });
            if entering {
                self.stop_fade_timer();
                self.settle_entrance(false);
            }
            for w in &mut self.windows {
                if let Some(to) = dim {
                    if w.stack.set_dim(to).is_err() {
                        self.cancel_by(Cancel::Broken("the colour picker's dim failed"));
                        return;
                    }
                    w.commit_pending = true;
                }
                w.forget_marks();
            }
            self.redraw();
        }
    }

    /// Applies a live dark/light theme flip while a session is open: switches the
    /// compositor's Studio Vignette surface, updates each window's acrylic backdrop dim,
    /// and repaints the marks layer in the new theme.
    fn refresh_theme(&mut self, dark: bool, contrast: bool) {
        let Some(s) = &mut self.session else { return };
        if s.dark == dark && !contrast {
            return;
        }
        s.dark = dark;
        s.accent = snip_render::contrast::accent_for_theme(dark);
        let base_dim = dim_for_theme(dark);
        for w in &mut self.windows {
            if let Ok(switched) = w.stack.set_dim_theme(dark)
                && switched
            {
                w.commit_pending = true;
            }
            w.backdrop.set_dim(base_dim);
            w.forget_marks();
        }
        self.redraw();
    }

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

    /// The overlay closes for `reason`, which is not the user's: a selection with something
    /// drawn on it (a caption being typed too) goes out as Copy sends it, the windows hidden
    /// at once. False, and nothing done, without one.
    fn copy_drawing(&mut self, reason: CloseReason) -> bool {
        let Some(token) = Self::closed_commit_token(reason) else {
            return false;
        };
        let Some(s) = self.session.as_mut().filter(|s| s.is_snip()) else {
            return false;
        };
        let Some(region) = s.selection.region().cloned() else {
            return false;
        };
        let Some(drawing) = capture_drawing(s) else {
            return false;
        };
        info!(
            reason = reason.describe(),
            "overlay closed; what was drawn is copied"
        );
        s.zone_log.outcome = Some(reason.describe());
        self.closed_copy = true;
        let result = OverlayResult::Copy(region, Some(drawing));
        self.close_with_result(result, Closing::Forced(reason), token);
        true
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

    /// The timer's check that the open overlay can still be seen and used: see
    /// [`watch_step`]. The input desktop is checked too, in case the session notices are
    /// missing.
    fn watch(&mut self) {
        if self.session.is_none() {
            return;
        }
        if !(self.desktop_check)() {
            self.cancel(CloseReason::DesktopSwitched);
            return;
        }
        self.focus_moved((self.foreground)(), true);
        self.repair_focus();
        // A lost worker message must not leave the edge grid waiting past its deadline.
        self.take_clean();
    }

    /// A focused session whose window is in front but without the keyboard focus (the
    /// activation that should have brought it did not, [`State::on_foreground_done`]): the focus
    /// goes to that window, as the helper's answer once did at once.
    ///
    /// Ordinary desktop sessions follow `20f6f5e` directly with zero `owns_window` or worker
    /// slot checks. Game sessions verify worker slots (readiness first, observations second)
    /// and classify the fresh foreground sample through [`State::bound_check_with`] BEFORE
    /// checking keyboard focus so a mid-tick foreign switch cancels immediately and revokes
    /// restore permanently.
    fn repair_focus(&mut self) {
        if self.session.is_none() {
            return;
        }
        if !self.is_game_session() {
            let Some(s) = &self.session else { return };
            if s.activation != Activation::Focused
                || !s.had_focus
                || self.foreground_pending.is_some()
            {
                return;
            }
            let front = (self.foreground)();
            if front != 0
                && self.is_overlay_hwnd(front)
                && !self.is_overlay_hwnd((self.focus_now)())
            {
                info!("overlay: the focus had not come with the activation; set it");
                (self.set_focus)(front);
            }
            return;
        }
        if self.verify_game_worker_slots() != WorkerSlotsStatus::CleanAndReady {
            return;
        }
        let Some((activation, had_focus, shown_over, over_game, has_handover)) =
            self.session.as_ref().map(|s| {
                (
                    s.activation,
                    s.had_focus,
                    s.shown_over,
                    s.is_game_session(),
                    s.handover.is_some(),
                )
            })
        else {
            return;
        };
        if activation != Activation::Focused || !had_focus {
            return;
        }
        let front = (self.foreground)();
        match self.bound_check_with(shown_over, front) {
            BoundForeground::Facet { overlay: true, .. } => {
                if !self.is_overlay_hwnd((self.focus_now)()) {
                    info!("overlay: the focus had not come with the activation; set it");
                    (self.set_focus)(front);
                }
            }
            BoundForeground::Foreign(_) if over_game || !has_handover => {
                self.cancel_foreign_loss();
            }
            _ => {}
        }
    }

    /// The foreground window is `foreground` now (0 for none): [`watch_step`] says what the
    /// open overlay does. From the watch timer (`timer`) all of it; from a message saying
    /// the overlay lost the activation, only a cancel for the focus gone to another program
    /// ([`WatchStep::FocusLeft`]): the timer sees the rest, the overlay's entrance among it.
    fn focus_moved(&mut self, foreground: isize, timer: bool) {
        let game_active = self.is_game_session()
            || self
                .exit
                .as_ref()
                .is_some_and(|e| e.session.is_game_session())
            || self.exit_restore_pending.is_some();
        if !game_active {
            // Ordinary desktop (20f6f5e): wait up to FOREGROUND_HELPER_WAIT for a desktop
            // helper Show; past that, drop pending (never queueing into cancelled_foreground)
            // and let watch_step decide so desktop sessions never get stuck.
            let Some((activation, had_focus, shown_over, shell)) = self
                .session
                .as_ref()
                .map(|s| (s.activation, s.had_focus, s.shown_over, s.shell))
            else {
                return;
            };
            if let Some(p) = self.foreground_pending.as_ref() {
                if p.since.elapsed() < FOREGROUND_HELPER_WAIT {
                    return;
                }
                self.foreground_gate.cancel();
                if let Some(dropped) = self.foreground_pending.take() {
                    let _ = dropped.reply.take();
                    self.recycle_take_reply(dropped.reply);
                }
            }
            if shell != ShellCheck::Idle {
                return;
            }
            let handover = self.session.as_mut().and_then(|s| {
                s.handover = s.handover.filter(|h| h.on(Instant::now()));
                s.handover
            });
            let ours = self.is_overlay_hwnd(foreground);
            let app = ours || (foreground != 0 && (self.owns_window)(foreground));
            let step = watch_step(
                activation,
                had_focus,
                shown_over,
                foreground,
                ours,
                app,
                handover.is_some(),
                self.full_screen_check,
            );
            if !timer && !matches!(step, WatchStep::FocusLeft | WatchStep::Retake) {
                return;
            }
            match step {
                WatchStep::Stay => {
                    if ours
                        && let Some(s) = self.session.as_mut()
                        && !s.had_focus
                    {
                        s.had_focus = true;
                        (self.free_clip)();
                    }
                }
                WatchStep::KeysFromHook => {
                    if activation == Activation::Focused && foreground != 0 && !app {
                        if had_focus {
                            // Desktop session lost focus to a verified full-screen game:
                            // `watch_step` already verified `full_screen_check() == Some(foreground)`.
                            self.adopt_game_window(foreground);
                        } else if let Some(fs_hwnd) =
                            (self.full_screen_check)().filter(|&h| h == foreground)
                        {
                            // A window classified as desktop went full-screen before Facet
                            // ever owned focus (e.g. while Show timed out): recheck
                            // full-screen once and bind the verified matching game before
                            // enabling hook input.
                            self.adopt_game_window(fs_hwnd);
                        }
                    }
                    info!(
                        had_focus,
                        "overlay: not in front; its keys come from the keyboard hook"
                    );
                    self.fallback_to_unfocused();
                }
                WatchStep::Close(reason) => self.cancel(reason),
                WatchStep::FocusLeft => self.cancel_by(Cancel::FocusLeft),
                WatchStep::Retake => {
                    let tried = handover
                        .filter(|_| !self.test_mode)
                        .map(|h| snip_win::try_foreground(h.target));
                    let retaken = tried.is_some_and(|t| t.ours);
                    if retaken {
                        if !self.test_mode {
                            for w in &self.windows {
                                set_no_activate(w.hwnd, false);
                            }
                        }
                        if let Some(s) = self.session.as_mut() {
                            s.had_focus = true;
                            s.cursor_trap = None;
                        }
                        (self.free_clip)();
                        self.raw_input.remove();
                        self.start_slow_pointer();
                        self.set_activation(Activation::Focused);
                    } else {
                        // Refused: its keys come from the hook over what is in front now,
                        // which the next tick then leaves alone.
                        if !app && let Some(s) = self.session.as_mut() {
                            s.shown_over = foreground;
                        }
                        self.fallback_to_unfocused();
                    }
                    info!(
                        has_foreground = foreground != 0,
                        retaken,
                        keys_from_hook = !retaken,
                        attach_tried = tried.map(|t| t.attach_tried),
                        attached = tried.map(|t| t.attached),
                        set_foreground = tried.map(|t| t.set),
                        since_in_front_ms = handover.map(|h| snip_capture::ms(
                            Instant::now().saturating_duration_since(h.since)
                        )),
                        "overlay: focus left during the shell handover; kept"
                    );
                }
            }
            return;
        }
        // Game session: check readiness/expiry FIRST and worker observations SECOND BEFORE
        // looking at the UI's foreground snapshot or deciding anything on timeout.
        if self.verify_game_worker_slots() == WorkerSlotsStatus::Cancelled {
            return;
        }
        if self
            .pending_game_pointer
            .as_ref()
            .is_some_and(|b| b.since.elapsed() > PENDING_GAME_POINTER_MAX_AGE)
        {
            self.pending_game_pointer = None;
        }
        let Some((activation, had_focus, shown_over, shell)) = self
            .session
            .as_ref()
            .map(|s| (s.activation, s.had_focus, s.shown_over, s.shell))
        else {
            if let Some(target) = self
                .exit
                .as_ref()
                .filter(|e| e.session.restore_allowed)
                .map(|e| e.session.shown_over)
                && matches!(
                    self.bound_check_with(target, foreground),
                    BoundForeground::Foreign(_)
                )
            {
                self.revoke_all_restore();
            }
            return;
        };
        let bound_target = self
            .foreground_pending
            .as_ref()
            .map_or(shown_over, |p| p.shown_over);
        let status = self.bound_check_with(bound_target, foreground);
        let ours = matches!(status, BoundForeground::Facet { overlay: true, .. });
        let app = matches!(status, BoundForeground::Facet { .. });
        // While any game helper job for this session is unresolved:
        // - Confirmed Foreign cancels immediately.
        // - Before timeout: wait for the worker reply; never mark focused, release clip,
        //   commit, or run refusal.
        // - On UI timeout: cancel the job and close with no result.
        if let Some(p) = self.foreground_pending.clone() {
            if matches!(status, BoundForeground::Foreign(_)) {
                self.cancel_foreign_loss();
                return;
            }
            if p.since.elapsed() < FOREGROUND_HELPER_WAIT {
                return;
            }
            self.pending_game_pointer = None;
            self.cancel_foreground_helper(true);
            if p.purpose == ForegroundPurpose::Promote && !self.test_mode {
                for w in &self.windows {
                    set_no_activate(w.hwnd, true);
                }
            }
            info!(
                purpose = ?p.purpose,
                over_game = p.over_game,
                attempts = p.attempts,
                "overlay: game foreground helper timed out unresolved; closing with no result"
            );
            self.cancel(CloseReason::ForegroundChanged);
            return;
        }
        // A shell surface is being dismissed: the foreground is that dismissal's until it
        // ends ([`State::on_shell_timer`]), the surface going away among it.
        if shell != ShellCheck::Idle {
            return;
        }
        // Then the shell hands the foreground back, for a while ([`shell::HANDOVER_GRACE`]).
        let handover = self.session.as_mut().and_then(|s| {
            s.handover = s.handover.filter(|h| h.on(Instant::now()));
            s.handover
        });
        let step = watch_step(
            activation,
            had_focus,
            shown_over,
            foreground,
            ours,
            app,
            handover.is_some(),
            self.full_screen_check,
        );
        if !timer && !matches!(step, WatchStep::FocusLeft | WatchStep::Retake) {
            return;
        }
        match step {
            WatchStep::Stay => {
                if ours && self.session.as_ref().is_some_and(|s| !s.had_focus) {
                    if self.confirm_foreground_ownership_with(foreground, None) {
                        self.notify_routing_changed();
                    }
                } else if timer
                    && activation == Activation::Unfocused
                    && self
                        .session
                        .as_ref()
                        .is_some_and(|s| s.full_screen_game.is_some())
                    && !(self.full_screen_check)().is_some_and(|h| h == shown_over)
                    && let Some(s) = self.session.as_mut()
                {
                    // Revalidate full-screen status on the existing watch for unfocused game
                    // sessions: if the game went windowed on the same HWND, drop game VRR
                    // pacing and restore vblank_guard.
                    s.full_screen_game = None;
                    s.full_screen_app = None;
                }
            }
            WatchStep::KeysFromHook => {
                let over_game = self
                    .session
                    .as_ref()
                    .is_some_and(|s| s.restore_over_game || s.full_screen_game.is_some());
                if over_game && matches!(status, BoundForeground::Foreign(_)) {
                    self.cancel_foreign_loss();
                    return;
                }
                info!(
                    had_focus,
                    "overlay: not in front; its keys come from the keyboard hook"
                );
                self.fallback_to_unfocused();
            }
            WatchStep::Close(CloseReason::ForegroundChanged) => self.cancel_foreign_loss(),
            WatchStep::Close(reason) => self.cancel(reason),
            WatchStep::FocusLeft => {
                self.cancel_by(Cancel::FocusLeft);
            }
            WatchStep::Retake => {
                // As the dismissal takes it; never in tests, which must not take the
                // foreground from the user's desktop.
                let tried = handover
                    .filter(|_| !self.test_mode)
                    .map(|h| snip_win::try_foreground(h.target));
                let retaken =
                    tried.is_some_and(|t| t.ours) && self.confirm_foreground_ownership(None);
                if retaken {
                    if !self.test_mode {
                        for w in &self.windows {
                            set_no_activate(w.hwnd, false);
                        }
                    }
                    if let Some(s) = self.session.as_mut() {
                        s.cursor_trap = None;
                    }
                    self.raw_input.remove();
                    self.start_slow_pointer();
                    self.set_activation(Activation::Focused);
                } else {
                    // Still drawn on top: its keys come from the hook over that window.
                    self.fallback_to_unfocused();
                }
                info!(
                    has_foreground = foreground != 0,
                    retaken,
                    keys_from_hook = !retaken,
                    attach_tried = tried.map(|t| t.attach_tried),
                    attached = tried.map(|t| t.attached),
                    set_foreground = tried.map(|t| t.set),
                    since_in_front_ms = handover.map(|h| snip_capture::ms(
                        Instant::now().saturating_duration_since(h.since)
                    )),
                    "overlay: focus left during the shell handover; kept"
                );
            }
        }
    }

    /// Notifies Core (`on_activation_change`) so the keyboard hook's routing stays in sync,
    /// and takes the wheel from the program in front, or gives it back, to match
    /// ([`State::sync_wheel_sink`]).
    fn notify_activation(&mut self, activation: Activation) {
        self.cancel_zone_shortcut();
        if let Some(cb) = self.on_activation_change.as_ref() {
            cb(activation);
        }
        self.sync_wheel_sink();
    }

    /// Re-notifies Core to re-sync hook routing (for instance when `wants_hook_escape` turns
    /// off after a pending game acquisition finishes) without touching the active activation.
    fn notify_routing_changed(&self) {
        if let Some(cb) = self.on_activation_change.as_ref() {
            let activation = self
                .session
                .as_ref()
                .map_or(Activation::Focused, |s| s.activation);
            cb(activation);
        }
    }

    /// True when `hwnd` is one of this overlay's own windows.
    fn is_overlay_hwnd(&self, hwnd: isize) -> bool {
        hwnd != 0 && self.windows.iter().any(|w| w.hwnd.0 as isize == hwnd)
    }

    /// True when `hwnd` belongs to this overlay or another Facet window.
    fn is_app_hwnd(&self, hwnd: isize) -> bool {
        self.is_overlay_hwnd(hwnd) || (hwnd != 0 && (self.owns_window)(hwnd))
    }

    /// Single foreground guard: classifies `now_fg` against `bound_hwnd` once.
    ///
    /// Every decision point that commits state over a game MUST route through this guard
    /// (directly or via [`State::bound_check`], [`State::guard_game_input`],
    /// [`State::guard_commit_result`], or [`State::confirm_foreground_ownership_with`]):
    ///
    /// 1. Open / freeze / post-show (`State::show` pre-show and post-`SetWindowPos`)
    /// 2. Accepting game-routed input (`Overlay::on_hook_key`, `State::on_key`,
    ///    `State::on_down`, `State::on_up`, `State::on_right_down`, `State::on_middle_down`,
    ///    `State::on_wheel`)
    /// 3. Committing a result (`State::close_as` for non-Cancelled results,
    ///    `State::finish_instant_record`, `State::finish_held`,
    ///    `State::finish_record_handoff`, `State::start_recording`)
    /// 4. Running the refusal action (`State::finish_promote_refused`)
    /// 5. Promotion, retry, watch, and helper replies (`State::promote_to_focused`,
    ///    `State::focus_moved`, `State::on_foreground_done`,
    ///    `State::repair_cancelled_foreground`)
    /// 6. Restore and hide (`State::restore_foreground_if_ours` via `start_exit` and `hide`,
    ///    `State::hand_back_if_ours`)
    /// 7. Releasing the clip & marking focused (`State::confirm_foreground_ownership_with`,
    ///    `State::confirm_foreground_ownership`, `State::finish_promote_succeeded`,
    ///    `State::on_shell_timer`, `WatchStep::Retake`, `WatchStep::Stay`)
    pub(super) fn bound_check_with(&self, bound_hwnd: isize, now_fg: isize) -> BoundForeground {
        #[cfg(any(debug_assertions, test))]
        self.bound_guard_checks
            .set(self.bound_guard_checks.get().wrapping_add(1));
        if now_fg == 0 {
            return BoundForeground::Unknown;
        }
        if self.is_overlay_hwnd(now_fg) {
            return BoundForeground::Facet {
                hwnd: now_fg,
                overlay: true,
            };
        }
        if self.is_app_hwnd(now_fg) {
            return BoundForeground::Facet {
                hwnd: now_fg,
                overlay: false,
            };
        }
        if bound_hwnd == 0 {
            return BoundForeground::Unknown;
        }
        if now_fg == bound_hwnd {
            return BoundForeground::Game(bound_hwnd);
        }
        if self.is_app_hwnd(bound_hwnd) {
            return BoundForeground::Unknown;
        }
        BoundForeground::Foreign(now_fg)
    }

    /// Reads the live foreground once and classifies it against the open session's bound
    /// target through [`State::bound_check_with`].
    pub(super) fn bound_check(&self) -> BoundForeground {
        let bound = self.session.as_ref().map_or(0, |s| s.shown_over);
        self.bound_check_with(bound, (self.foreground)())
    }

    /// True when the active session (or any pending/cancelled helper job for it) is bound to
    /// a verified full-screen game (or unverified full-screen check) and runs under the
    /// fail-closed game state machine. Ordinary desktop sessions return `false`.
    pub(super) fn is_game_session(&self) -> bool {
        let sid = self
            .session
            .as_ref()
            .map_or(self.current_session_id, |s| s.session_id);
        self.session.as_ref().is_some_and(Session::is_game_session)
            || self.foreground_pending.as_ref().is_some_and(|p| {
                (p.over_game || p.purpose == ForegroundPurpose::Promote)
                    && (self.session.is_none() || p.session_id == sid)
            })
            || self
                .cancelled_foreground
                .iter()
                .any(|c| c.session_id == sid && c.over_game && !c.reply.is_ready())
    }

    /// True when the open session requires live foreground verification before accepting
    /// game-routed input or committing a result. Returns `false` on ALL ordinary desktop
    /// sessions (whether focused, waiting on a desktop helper, or unfocused after timeout) so
    /// desktop input and commits follow `20f6f5e` with zero extra foreground reads.
    pub(super) fn needs_bound_guard(&self) -> bool {
        self.has_unresolved_foreground_job()
            || self.session.as_ref().is_some_and(Session::is_game_session)
    }

    /// True while any **game** foreground helper Take job (`over_game` or `Promote`) for the
    /// active (or closing) session is still unresolved: either active in `foreground_pending`,
    /// or cancelled into `cancelled_foreground` for this session while the worker has not yet
    /// published its observations into `reply`. Ordinary desktop `Show` jobs never count as
    /// unresolved.
    pub(super) fn has_unresolved_foreground_job(&self) -> bool {
        let sid = self
            .session
            .as_ref()
            .map_or(self.current_session_id, |s| s.session_id);
        self.foreground_pending.as_ref().is_some_and(|p| {
            (p.over_game || p.purpose == ForegroundPurpose::Promote)
                && (self.session.is_none() || p.session_id == sid)
        }) || self
            .cancelled_foreground
            .iter()
            .any(|c| c.session_id == sid && c.over_game && !c.reply.is_ready())
    }

    /// Verifies all relevant game worker reply slots in strict two-phase order:
    /// 1. **Readiness & grace check FIRST** (pure atomic loads + `Instant` checks, zero
    ///    callbacks): records whether any same-session game job is still pending or any
    ///    cancelled game slot is not yet ready (and whether any unready cancelled game slot
    ///    exceeded [`CANCELLED_FOREGROUND_GRACE`]).
    /// 2. **Observation inspection SECOND**: inspects every ready same-session game reply slot
    ///    (plus `exit_restore_pending` and `session_restore_revoke`).
    ///
    /// Because readiness is monotonically `false -> true` while the UI thread owns the slot,
    /// checking readiness before inspection eliminates the publication race where a slot
    /// transitions to ready with a foreign observation after inspection skipped it.
    pub(super) fn verify_game_worker_slots(&mut self) -> WorkerSlotsStatus {
        let sid = self
            .session
            .as_ref()
            .map_or(self.current_session_id, |s| s.session_id);
        let has_pending_game = self.foreground_pending.as_ref().is_some_and(|p| {
            (p.over_game || p.purpose == ForegroundPurpose::Promote)
                && (self.session.is_none() || p.session_id == sid)
        });
        let mut any_cancelled_unready = false;
        let mut any_cancelled_expired = false;
        for c in &self.cancelled_foreground {
            if c.session_id == sid && c.over_game && !c.reply.is_ready() {
                any_cancelled_unready = true;
                if c.cancelled_at.elapsed() >= CANCELLED_FOREGROUND_GRACE {
                    any_cancelled_expired = true;
                }
            }
        }
        if self.poll_worker_observations() {
            return WorkerSlotsStatus::Cancelled;
        }
        if any_cancelled_expired {
            info!(
                session_id = sid,
                "overlay: cancelled game foreground worker exceeded grace period; closing with no result"
            );
            if self.session.is_some() {
                self.cancel_foreign_loss();
            } else {
                self.revoke_all_restore();
            }
            return WorkerSlotsStatus::Cancelled;
        }
        if has_pending_game || any_cancelled_unready {
            return WorkerSlotsStatus::Unresolved;
        }
        WorkerSlotsStatus::CleanAndReady
    }

    /// Single choke point for writing a non-`Cancelled` [`OverlayResult`] into `self.result`.
    /// Requires a [`CommitToken`] that only the foreground guard inside `fg_tokens` can mint.
    pub(super) fn commit_result(
        &mut self,
        result: OverlayResult,
        source: CaptureSource,
        token: CommitToken,
    ) {
        self.result.commit_result(result, source, token);
    }

    /// Single choke point for writing `OverlayResult::Cancelled` into `self.result`.
    pub(super) fn commit_cancelled(&mut self, frozen: Frozen) {
        self.result.commit_cancelled(frozen);
    }

    /// Inspects every HWND in a worker's `observed` log against `bound_hwnd`, returning
    /// `true` if ANY observed window classifies as `BoundForeground::Foreign(_)`.
    /// On non-game desktop opens (`!over_game`), compares HWNDs directly before falling back
    /// to `bound_check_with` so desktop replies perform zero extra `owns_window` lookups.
    fn reply_has_foreign(&self, bound_hwnd: isize, over_game: bool, observed: &[isize]) -> bool {
        for &obs in observed {
            if obs == 0 || self.is_overlay_hwnd(obs) {
                continue;
            }
            if !over_game && bound_hwnd != 0 && obs == bound_hwnd {
                continue;
            }
            if matches!(
                self.bound_check_with(bound_hwnd, obs),
                BoundForeground::Foreign(_)
            ) {
                return true;
            }
        }
        false
    }

    /// Polls any completed-but-undispatched **game** worker reply slots (active game Take,
    /// same-session cancelled game Takes, active close-time Restore, and the shared
    /// session-wide `session_restore_revoke` flag) BEFORE any game UI decision.
    ///
    /// Returns `true` if a foreign observation was detected (permanently revoking restore
    /// and cancelling any open session with no result).
    pub(super) fn poll_worker_observations(&mut self) -> bool {
        let pending_foreign = self.foreground_pending.as_ref().is_some_and(|p| {
            (p.over_game || p.purpose == ForegroundPurpose::Promote)
                && p.reply
                    .inspect(|r| self.reply_has_foreign(p.shown_over, true, &r.observed))
                    .unwrap_or(false)
        });
        if pending_foreign {
            if self.session.is_some() {
                self.cancel_foreign_loss();
            } else {
                self.revoke_all_restore();
            }
            return true;
        }
        let current_sid = self.current_session_id;
        let cancelled_foreign = self.cancelled_foreground.iter().any(|c| {
            c.session_id == current_sid
                && c.over_game
                && c.reply
                    .inspect(|r| self.reply_has_foreign(c.shown_over, true, &r.observed))
                    .unwrap_or(false)
        });
        if cancelled_foreign {
            if self.session.is_some() {
                self.cancel_foreign_loss();
            } else {
                self.revoke_all_restore();
            }
            return true;
        }
        if let Some((saw_foreign, restored)) = self.exit_restore_pending.as_ref().and_then(|r| {
            r.reply.inspect(|rep| {
                (
                    self.reply_has_foreign(r.target, true, &rep.observed),
                    rep.restored,
                )
            })
        }) {
            if saw_foreign {
                if let Some(pending) = self.exit_restore_pending.take() {
                    let _ = pending.reply.take();
                    self.recycle_restore_reply(pending.reply);
                }
                self.revoke_all_restore();
                return true;
            }
            if restored {
                if let Some(exit) = self.exit.as_mut() {
                    exit.session.shown_over = 0;
                }
                if let Some(pending) = self.exit_restore_pending.take() {
                    let _ = pending.reply.take();
                    self.recycle_restore_reply(pending.reply);
                }
            }
        }
        if self.session_restore_revoke.is_revoked() && !self.restore_revoked {
            let open_over_game = self.session.as_ref().is_some_and(|s| {
                s.restore_over_game
                    || s.full_screen_game.is_some()
                    || self
                        .foreground_pending
                        .as_ref()
                        .is_some_and(|p| p.over_game)
            });
            if open_over_game {
                self.cancel_foreign_loss();
                return true;
            }
            self.revoke_all_restore();
            if self.session.is_none() {
                return true;
            }
        }
        false
    }

    /// Permanently revokes restore permission for the current/closing session and any
    /// queued/cancelled helper replies so a confirmed foreign switch can never hand focus back
    /// to the game on cancel, hide, or a stale helper reply.
    pub(super) fn revoke_all_restore(&mut self) {
        self.restore_revoked = true;
        self.session_restore_revoke.revoke();
        self.restore_gate.cancel();
        self.exit_restore_pending = None;
        if let Some(s) = self.session.as_mut() {
            s.revoke_restore();
        }
        if let Some(e) = self.exit.as_mut() {
            e.session.revoke_restore();
        }
        if let Some(p) = self.foreground_pending.as_mut() {
            p.shown_over = 0;
        }
        for c in &mut self.cancelled_foreground {
            c.shown_over = 0;
        }
    }

    /// Cancels the session immediately upon observing a confirmed foreign foreground window:
    /// restores `WS_EX_NOACTIVATE` if a promotion was in flight, cancels pending helper takes
    /// and restores, permanently revokes restore permission (`restore_revoked = true`,
    /// `session_restore_revoke` tripped, `restore_allowed = false`, `shown_over = 0`), and
    /// closes with [`CloseReason::ForegroundChanged`].
    pub(super) fn cancel_foreign_loss(&mut self) {
        self.pending_game_pointer = None;
        let was_promoting = self
            .foreground_pending
            .as_ref()
            .is_some_and(|p| p.purpose == ForegroundPurpose::Promote);
        self.cancel_foreground_helper(true);
        self.revoke_all_restore();
        if was_promoting && !self.test_mode {
            for w in &self.windows {
                set_no_activate(w.hwnd, true);
            }
        }
        self.cancel(CloseReason::ForegroundChanged);
    }

    /// Processes an already-published **game** helper reply waiting in the Win32 message queue
    /// for `WM_OVERLAY_FOREGROUND` before handling pointer input, so a legitimate drag right
    /// after foreground acquisition is never discarded.
    ///
    /// - No-op on ordinary desktop sessions (desktop never blocks on helper replies).
    /// - Never runs while the worker is still in flight (`!reply.is_ready()`): commits stay
    ///   blocked until the worker publishes.
    /// - Checks cancelled game slots for expiry and foreign observations first.
    /// - Never eagerly dispatches a refused `Promote` (`set == false`), so pointer input never
    ///   triggers the committing refusal action as a side effect.
    fn dispatch_published_foreground_reply(&mut self) {
        if !self.is_game_session() {
            return;
        }
        let sid = self
            .session
            .as_ref()
            .map_or(self.current_session_id, |s| s.session_id);
        let mut any_cancelled_unready = false;
        let mut cancelled_expired = false;
        for c in &self.cancelled_foreground {
            if c.session_id == sid && c.over_game && !c.reply.is_ready() {
                any_cancelled_unready = true;
                if c.cancelled_at.elapsed() >= CANCELLED_FOREGROUND_GRACE {
                    cancelled_expired = true;
                }
            }
        }
        if self.poll_worker_observations() {
            return;
        }
        if cancelled_expired {
            if self.session.is_some() {
                self.cancel_foreign_loss();
            } else {
                self.revoke_all_restore();
            }
            return;
        }
        if any_cancelled_unready {
            return;
        }
        let ready = self.foreground_pending.as_ref().and_then(|p| {
            if !(p.over_game || p.purpose == ForegroundPurpose::Promote) {
                return None;
            }
            let set = p.reply.inspect(|r| r.set)?;
            if p.purpose == ForegroundPurpose::Show || set {
                Some((p.generation, set))
            } else {
                None
            }
        });
        if let Some((generation, set)) = ready {
            self.on_foreground_done(generation, set);
        }
    }

    /// Replays a game pointer press (and any retained drag motion/release) that arrived while
    /// a verified game foreground helper job was still in flight, ONLY after all same-session
    /// game slots are verified ready and clean, the press belongs to this session, has not
    /// expired, and passes [`State::guard_game_input`].
    fn replay_pending_game_pointer(&mut self) {
        let Some(buf) = self.pending_game_pointer.take() else {
            return;
        };
        let Some(sid) = self.session.as_ref().map(|s| s.session_id) else {
            return;
        };
        if buf.session_id != sid
            || buf.since.elapsed() > PENDING_GAME_POINTER_MAX_AGE
            || self.restore_revoked
            || self.session_restore_revoke.is_revoked()
            || self.verify_game_worker_slots() != WorkerSlotsStatus::CleanAndReady
        {
            return;
        }
        if self.needs_bound_guard() && !self.guard_game_input(false) {
            return;
        }
        let saved_shift = self.mouse_shift;
        self.mouse_shift = buf.shift;
        self.on_down(buf.down);
        for pt in buf.moves {
            if self.session.is_none() {
                break;
            }
            self.on_move_handled(pt, true, None, Instant::now());
        }
        if let Some(up) = buf.up
            && self.session.is_some()
        {
            self.on_up(up);
        }
        self.mouse_shift = saved_shift;
    }

    /// Single foreground guard for game-routed input (hook keys, clicks, wheel).
    ///
    /// - Ordinary desktop sessions (`!needs_bound_guard()`) pass directly.
    /// - Game sessions check slot readiness & grace FIRST, then inspect replies
    ///   ([`State::verify_game_worker_slots`]) so a publication race can never authorize input.
    /// - `Foreign(_)`: cancels immediately via [`State::cancel_foreign_loss`] and returns
    ///   `false` (for Esc as well, closing with no result and revoking restore).
    /// - `Esc`: ALWAYS allowed (on `Game`, `Facet`, or `Unknown`, even while a helper job
    ///   is unresolved) so Esc always closes with no result.
    /// - Non-Esc input while ANY game foreground helper job is unresolved: ignored (`false`)
    ///   so nothing commits while in flight.
    /// - `Unknown`: rejects every non-Esc input.
    /// - `Game(_)` / `Facet { overlay: true }`: allows input once all slots are ready & clean.
    pub(super) fn guard_game_input(&mut self, is_escape: bool) -> bool {
        if !self.needs_bound_guard() {
            return self.session.is_some();
        }
        let slots = self.verify_game_worker_slots();
        if slots == WorkerSlotsStatus::Cancelled {
            return false;
        }
        let Some(unfocused) = self
            .session
            .as_ref()
            .map(|s| s.activation == Activation::Unfocused)
        else {
            return false;
        };
        let status = self.bound_check();
        if is_escape {
            return match status {
                BoundForeground::Foreign(_) => {
                    self.cancel_foreign_loss();
                    false
                }
                BoundForeground::Game(_)
                | BoundForeground::Facet { .. }
                | BoundForeground::Unknown => true,
            };
        }
        if matches!(status, BoundForeground::Foreign(_)) {
            self.cancel_foreign_loss();
            return false;
        }
        if slots == WorkerSlotsStatus::Unresolved {
            return false;
        }
        match status {
            BoundForeground::Game(_) | BoundForeground::Facet { overlay: true, .. } => true,
            BoundForeground::Facet { overlay: false, .. } if !unfocused => true,
            BoundForeground::Unknown | BoundForeground::Facet { overlay: false, .. } => false,
            BoundForeground::Foreign(_) => unreachable!(),
        }
    }

    /// Single confirmed-ownership path using a freshly read `live_fg` sample. For game
    /// sessions, requires all relevant game worker slots to be ready and clean FIRST
    /// ([`State::verify_game_worker_slots`]), refuses when restore is revoked, verifies
    /// `Facet { overlay: true }` through [`State::bound_check_with`], cancels queued
    /// repairs/restores, advances `confirmed_take_generation`, sets `had_focus = true`, and
    /// releases any game cursor clip ONLY once ownership is verified.
    fn confirm_foreground_ownership_with(
        &mut self,
        live_fg: isize,
        take_generation: Option<usize>,
    ) -> bool {
        if self.is_game_session()
            && self.verify_game_worker_slots() != WorkerSlotsStatus::CleanAndReady
        {
            return false;
        }
        if self.restore_revoked || self.session_restore_revoke.is_revoked() {
            return false;
        }
        let bound = self.session.as_ref().map_or(0, |s| s.shown_over);
        #[cfg(any(debug_assertions, test))]
        let checks_before = self.bound_guard_checks.get();
        let status = self.bound_check_with(bound, live_fg);
        #[cfg(any(debug_assertions, test))]
        debug_assert!(self.bound_guard_checks.get() > checks_before);
        if !matches!(status, BoundForeground::Facet { overlay: true, .. }) {
            return false;
        }
        self.restore_gate.cancel();
        let generation = take_generation.unwrap_or(self.foreground_generation);
        self.confirmed_take_generation = self.confirmed_take_generation.max(generation);
        if let Some(s) = self.session.as_mut() {
            s.had_focus = true;
        }
        (self.free_clip)();
        true
    }

    /// Re-reads the live foreground window and confirms overlay ownership through
    /// [`State::confirm_foreground_ownership_with`].
    fn confirm_foreground_ownership(&mut self, take_generation: Option<usize>) -> bool {
        let live_fg = (self.foreground)();
        self.confirm_foreground_ownership_with(live_fg, take_generation)
    }

    /// Binds an open session to a verified full-screen game HWND (e.g. when Start/shell
    /// dismisses back to a game), recording the off-UI-thread restore policy for promotion,
    /// repair, and exit. Refuses unverifiable (`0` or Facet) handles.
    fn adopt_game_window(&mut self, game_hwnd: isize) {
        if game_hwnd == 0 || self.is_app_hwnd(game_hwnd) {
            return;
        }
        let game_monitor = self
            .session
            .as_ref()
            .and_then(|s| self.windows.get(s.bar_window))
            .or_else(|| self.windows.first())
            .map(|w| w.monitor.bounds);
        if let Some(s) = self.session.as_mut() {
            s.shown_over = game_hwnd;
            s.restore_over_game = true;
            s.restore_allowed = !self.restore_revoked && !self.session_restore_revoke.is_revoked();
            s.open_full_screen_app = (game_hwnd, true);
            if s.full_screen_game.is_none() {
                s.full_screen_game = Some(game_monitor);
            }
        }
    }

    /// True while an open focused session over a game does not yet have confirmed ownership
    /// (including while waiting on a helper request OR across a transient null foreground).
    fn wants_hook_escape(&self) -> bool {
        self.session.as_ref().is_some_and(|s| {
            s.activation == Activation::Focused
                && !s.had_focus
                && (s.restore_over_game
                    || s.full_screen_game.is_some()
                    || self
                        .foreground_pending
                        .as_ref()
                        .is_some_and(|p| p.over_game))
        })
    }

    /// Whether the wheel is the overlay's by a hook ([`snip_win::WheelSink`]): while the
    /// session is open without the focus, the program in front (a full-screen game) would
    /// get it otherwise, through its focus window and raw input.
    fn wants_wheel_sink(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|s| s.activation == Activation::Unfocused)
    }

    /// Installs the wheel hook while [`State::wants_wheel_sink`], removes it once not (a
    /// test overlay never installs one). Installing never waits for the hook.
    fn sync_wheel_sink(&mut self) {
        let wants = self.wants_wheel_sink() && !self.test_mode;
        let target = self.windows.first().map(|w| w.hwnd.0 as isize);
        let Some(s) = self.session.as_mut() else {
            return;
        };
        match (wants, s.wheel_sink.is_some(), target) {
            (true, false, Some(target)) => match snip_win::WheelSink::install(target, WHEEL_FEED) {
                Ok(sink) => s.wheel_sink = Some(sink),
                Err(e) => warn!("overlay: the wheel stays with the program in front: {e}"),
            },
            (false, true, _) => s.wheel_sink = None,
            _ => {}
        }
    }

    /// Updates the open session's activation if it differs from `next` and notifies Core.
    fn set_activation(&mut self, next: Activation) {
        if next == Activation::Unfocused {
            self.cancel_foreground_helper(true);
        }
        let changed = self.session.as_mut().is_some_and(|s| {
            let diff = s.activation != next;
            s.activation = next;
            s.markup.enable_labels(next == Activation::Focused);
            diff
        });
        if changed {
            self.notify_activation(next);
        }
    }

    /// Downgrades an open session to [`Activation::Unfocused`]: cancels pending foreground
    /// helper retries, keeps `WS_EX_NOACTIVATE` consistent, arms [`cursor_trap::CursorTrap`]
    /// and `RIDEV_INPUTSINK` raw input, and notifies Core to sync key routing. Never mutates
    /// `shown_over` so an unknown (`0`) or revoked binding can never adopt a window later.
    /// Discards any buffered game pointer press unless preserved explicitly for a clean final
    /// `Show` refusal via [`State::fallback_to_unfocused_keeping_pointer`].
    fn fallback_to_unfocused(&mut self) {
        self.fallback_to_unfocused_inner(false);
    }

    fn fallback_to_unfocused_keeping_pointer(&mut self) {
        self.fallback_to_unfocused_inner(true);
    }

    fn fallback_to_unfocused_inner(&mut self, keep_pending_pointer: bool) {
        if !keep_pending_pointer {
            self.pending_game_pointer = None;
        }
        self.cancel_foreground_helper(true);
        // Release any active slow-pointer ClipCursor before switching raw input away from
        // foreground-only mode.
        self.suspend_slow();
        if !self.test_mode {
            for w in &self.windows {
                set_no_activate(w.hwnd, true);
            }
        }
        if let Some(s) = self.session.as_mut() {
            s.had_focus = false;
            if s.cursor_trap.is_none() {
                s.cursor_trap = Some(cursor_trap::CursorTrap::new());
            }
        }
        self.start_cursor_trap_raw_input();
        self.set_activation(Activation::Unfocused);
        // Already unfocused (a shell surface's wait) notifies nothing: the hook all the same.
        self.sync_wheel_sink();
    }

    /// Registers background raw mouse input (`RIDEV_INPUTSINK`) on the bar/primary overlay
    /// window so [`cursor_trap::CursorTrap::on_raw_delta`] observes real mouse motion even
    /// while a foreground game holds focus and pins the cursor.
    fn start_cursor_trap_raw_input(&mut self) {
        if self.test_mode {
            return;
        }
        let target = self
            .session
            .as_ref()
            .and_then(|s| self.windows.get(s.bar_window))
            .or_else(|| self.windows.first())
            .map(|w| w.hwnd);
        if let Some(hwnd) = target {
            self.raw_input.register_input_sink(hwnd);
        }
    }

    /// Handles `WM_INPUT`: feeds the cursor-trap detector while `RIDEV_INPUTSINK` is active
    /// (skipping monitor-edge stops so dragging into a screen border never false-triggers),
    /// otherwise hands the report to the slow pointer.
    fn on_raw_input_message(&mut self, lp: LPARAM) {
        if self.raw_input.input_sink() {
            let Some(m) = slow_pointer::read_raw(lp) else {
                return;
            };
            if m.absolute || (m.dx == 0 && m.dy == 0) {
                return;
            }
            let Some(pos) = (self.pointer_now)() else {
                return;
            };
            let ahead = Point {
                x: pos.x + m.dx.signum(),
                y: pos.y + m.dy.signum(),
            };
            if self.layout.monitor_at(ahead).is_none() {
                return;
            }
            self.on_cursor_trap_raw_delta(m.dx, m.dy, pos, Instant::now());
        } else {
            self.on_raw_input(lp);
        }
    }

    /// Feeds a relative raw mouse report into the unfocused cursor-trap detector and
    /// promotes the overlay to focused if a foreground game is pinning the pointer.
    fn on_cursor_trap_raw_delta(&mut self, dx: i32, dy: i32, pos: Point, now: Instant) {
        let triggered = self
            .session
            .as_mut()
            .filter(|s| s.activation == Activation::Unfocused)
            .and_then(|s| s.cursor_trap.as_mut())
            .is_some_and(|trap| trap.on_raw_delta(dx, dy, pos, now));
        if triggered {
            self.trap_broken();
        }
    }

    /// A foreground game's cursor trap was found: the paces forget the moves of the trap
    /// (the first real move after starts afresh), then the overlay takes the focus
    /// ([`State::promote_to_focused`]).
    fn trap_broken(&mut self) {
        if let Some(s) = &mut self.session {
            s.zones.forget_pace();
            s.loupe_pace.forget();
        }
        self.promote_to_focused();
    }

    /// Cancels every queued or waiting foreground helper retry via [`State::foreground_gate`].
    /// When `clear_pending` is true (downgrade / timeout / reuse / destroy), records the
    /// cancelled generation in `cancelled_foreground` instead of discarding it, so a switch
    /// that was already inside `SetForegroundWindow` can still repair stray focus if its
    /// reply arrives later. On session exit `clear_pending` stays false so `on_foreground_done`
    /// handles the exit restoration directly.
    pub(super) fn cancel_foreground_helper(&mut self, clear_pending: bool) {
        self.foreground_gate.cancel();
        if clear_pending && let Some(p) = self.foreground_pending.take() {
            if p.over_game || p.purpose == ForegroundPurpose::Promote {
                if self.cancelled_foreground.len() >= 16 {
                    self.cancelled_foreground.pop_front();
                }
                self.cancelled_foreground.push_back(CancelledForeground {
                    generation: p.generation,
                    session_id: p.session_id,
                    shown_over: p.shown_over,
                    over_game: true,
                    cancelled_at: Instant::now(),
                    reply: p.reply,
                });
            } else {
                let _ = p.reply.take();
                self.recycle_take_reply(p.reply);
            }
        }
    }

    /// Hands the foreground switch for `target` to the helper thread, so the UI thread keeps
    /// painting during it ([`snip_win::take_foreground_on_helper`]; fewer late entrance frames
    /// in `xtask smooth`, Esc right after an open kept: hands-on check 2026-12-11).
    /// False when it could not be handed over.
    fn foreground_on_helper(&mut self, target: HWND, shown_over: isize, over_game: bool) -> bool {
        self.queue_foreground_on_helper(
            target,
            shown_over,
            Instant::now(),
            1,
            ForegroundPurpose::Show,
            over_game,
        )
    }

    fn take_or_alloc_take_reply(&mut self) -> snip_win::ForegroundReplySlot {
        if let Some(mut slot) = self.reusable_take_reply.take()
            && slot.try_reset()
        {
            return slot;
        }
        snip_win::ForegroundReplySlot::new()
    }

    fn recycle_take_reply(&mut self, mut slot: snip_win::ForegroundReplySlot) {
        if slot.try_reset() || self.reusable_take_reply.is_none() {
            self.reusable_take_reply = Some(slot);
        }
    }

    fn take_or_alloc_restore_reply(&mut self) -> snip_win::RestoreReplySlot {
        if let Some(mut slot) = self.reusable_restore_reply.take()
            && slot.try_reset()
        {
            return slot;
        }
        snip_win::RestoreReplySlot::new()
    }

    fn recycle_restore_reply(&mut self, mut slot: snip_win::RestoreReplySlot) {
        if slot.try_reset() || self.reusable_restore_reply.is_none() {
            self.reusable_restore_reply = Some(slot);
        }
    }

    fn queue_foreground_on_helper(
        &mut self,
        target: HWND,
        shown_over: isize,
        since: Instant,
        attempts: u8,
        purpose: ForegroundPurpose,
        over_game: bool,
    ) -> bool {
        if self
            .session
            .as_ref()
            .is_some_and(|s| s.game_check_unverified && !s.restore_over_game)
        {
            return false;
        }
        // Rule 4: any newer foreground acquisition immediately invalidates queued repairs or
        // restores so a stale restore can never undo the new take.
        self.restore_gate.cancel();
        self.foreground_generation = self.foreground_generation.wrapping_add(1).max(1);
        let generation = self.foreground_generation;
        let session_id = self
            .session
            .as_ref()
            .map_or(self.current_session_id, |s| s.session_id);
        let is_game_job = over_game || purpose == ForegroundPurpose::Promote;
        let reply = self.take_or_alloc_take_reply();
        let req = snip_win::ForegroundRequest {
            hwnd: target.0 as isize,
            msg: WM_OVERLAY_FOREGROUND,
            wparam: generation,
            expected_foreground: shown_over,
            token: self.foreground_gate.next_token(),
            reply: reply.clone(),
            restore_revoke: is_game_job.then(|| self.session_restore_revoke.clone()),
            over_game: is_game_job,
        };
        if !(self.take_foreground_on_helper)(req) {
            self.recycle_take_reply(reply);
            return false;
        }
        self.foreground_pending = Some(ForegroundPending {
            generation,
            session_id,
            target,
            shown_over,
            since,
            attempts,
            purpose,
            over_game,
            reply,
        });
        true
    }

    fn restore_target_foreground(
        &mut self,
        target: isize,
        over_game: bool,
        allow_none_until: Option<Instant>,
        take_generation: usize,
        notify_hwnd: isize,
        restore_gen: usize,
    ) -> Option<snip_win::RestoreReplySlot> {
        if over_game {
            let expected_ours = self.windows.iter().map(|w| w.hwnd.0 as isize).collect();
            let reply = self.take_or_alloc_restore_reply();
            let req = snip_win::RestoreForegroundRequest {
                target,
                expected_ours,
                allow_none_until,
                take_generation,
                notify_hwnd,
                msg: if notify_hwnd != 0 {
                    WM_OVERLAY_RESTORE_DONE
                } else {
                    0
                },
                wparam: restore_gen,
                token: self.restore_gate.next_token(),
                reply: reply.clone(),
                restore_revoke: self.session_restore_revoke.clone(),
            };
            let ok = (self.restore_foreground_on_helper)(req);
            if !ok {
                self.recycle_restore_reply(reply);
                warn!(
                    take_generation,
                    "overlay: could not queue game foreground restore on helper"
                );
                return None;
            }
            Some(reply)
        } else {
            (self.restore_foreground)(target);
            None
        }
    }

    /// Completion callback for a close-time helper restore (`WM_OVERLAY_RESTORE_DONE`).
    /// Inspects every HWND observed by the restore worker first: any foreign observation
    /// permanently revokes restore permission so `hide()` never retries. Clears
    /// `exit.session.shown_over` once hand-back is confirmed.
    fn on_restore_done(&mut self, generation: usize, succeeded: bool) {
        let Some(pending) = self
            .exit_restore_pending
            .take_if(|r| generation != 0 && r.generation == generation)
        else {
            return;
        };
        let worker_reply = pending.reply.take();
        self.recycle_restore_reply(pending.reply);
        if pending.session_id != self.current_session_id {
            return;
        }
        let worker_saw_foreign = self.session_restore_revoke.is_revoked()
            || worker_reply
                .as_ref()
                .is_some_and(|rep| self.reply_has_foreign(pending.target, true, &rep.observed));
        if worker_saw_foreign {
            info!(
                generation,
                "overlay: restore worker observed foreign foreground; revoking restore permanently"
            );
            self.revoke_all_restore();
            return;
        }
        if succeeded {
            if let Some(exit) = self.exit.as_mut()
                && exit.session.session_id == pending.session_id
            {
                exit.session.shown_over = 0;
            }
        } else {
            warn!(
                generation,
                "overlay: close-time game foreground restore did not complete; retaining shown_over for hide check"
            );
        }
    }

    /// Repairs stray focus if a previously cancelled game helper request was already inside
    /// `SetForegroundWindow` when the session exited, downgraded, timed out, or reused the
    /// HWND and ended up moving foreground onto our overlay. Strictly fenced by `session_id`:
    /// late completions from an earlier session never touch a newer session.
    fn repair_cancelled_foreground(&mut self, cancelled: CancelledForeground, set: bool) {
        let reply = cancelled.reply.take();
        self.recycle_take_reply(cancelled.reply);
        // Strict session fence: a late reply from an earlier (possibly stalled) session can
        // never cancel, revoke, or interfere with a newer session. The sole exception is when
        // an earlier `SetForegroundWindow` (`set == true`) physically landed on the reused
        // overlay HWND while the newer session is an `Unfocused` game session: repair stray
        // focus back to the newer session's own verified `s.shown_over`.
        if cancelled.session_id != self.current_session_id {
            if set
                && !self.restore_revoked
                && !self.session_restore_revoke.is_revoked()
                && self.foreground_pending.is_none()
                && cancelled.generation > self.confirmed_take_generation
                && let Some(target) = self
                    .session
                    .as_ref()
                    .filter(|s| {
                        s.activation == Activation::Unfocused
                            && s.is_game_session()
                            && s.restore_allowed
                            && s.shown_over != 0
                            && !self.is_overlay_hwnd(s.shown_over)
                    })
                    .map(|s| s.shown_over)
                && self.is_overlay_hwnd((self.foreground)())
            {
                let _ =
                    self.restore_target_foreground(target, true, None, cancelled.generation, 0, 0);
                info!(
                    set,
                    generation = cancelled.generation,
                    "overlay: repaired stray foreground on reused unfocused game overlay"
                );
            }
            return;
        }
        if let Some(reply) = reply
            && self.reply_has_foreign(cancelled.shown_over, cancelled.over_game, &reply.observed)
        {
            if self.session.is_some() {
                self.cancel_foreign_loss();
            } else {
                self.revoke_all_restore();
            }
            return;
        }
        // Skip repair whenever a newer take wants our HWND or ownership has already been
        // confirmed at or after this generation, so a stale reply can never undo a newer
        // acquisition or success.
        if self
            .foreground_pending
            .as_ref()
            .is_some_and(|p| p.generation > cancelled.generation)
            || cancelled.generation <= self.confirmed_take_generation
        {
            return;
        }
        let current = (self.foreground)();
        match self.bound_check_with(cancelled.shown_over, current) {
            BoundForeground::Facet { overlay: true, .. } => {}
            BoundForeground::Foreign(_) => {
                if self.session.is_some() {
                    self.cancel_foreign_loss();
                } else {
                    self.revoke_all_restore();
                }
                return;
            }
            _ => {
                if self.session.is_some()
                    && self.pending_game_pointer.is_some()
                    && !self.has_unresolved_foreground_job()
                {
                    self.replay_pending_game_pointer();
                }
                return;
            }
        }
        let is_ours = |hwnd: isize| self.windows.iter().any(|w| w.hwnd.0 as isize == hwnd);
        let exit_restore_allowed = !self.restore_revoked
            && !self.session_restore_revoke.is_revoked()
            && self.exit.as_ref().is_none_or(|e| {
                e.session.session_id == cancelled.session_id && e.session.restore_allowed
            });
        let repair = match self.session.as_ref() {
            None => {
                if exit_restore_allowed
                    && cancelled.session_id == self.current_session_id
                    && cancelled.shown_over != 0
                    && !is_ours(cancelled.shown_over)
                {
                    Some((cancelled.shown_over, cancelled.over_game))
                } else {
                    None
                }
            }
            Some(s) if s.activation == Activation::Unfocused => {
                let target = if s.restore_allowed && s.shown_over != 0 && !is_ours(s.shown_over) {
                    s.shown_over
                } else if s.restore_allowed && cancelled.session_id == s.session_id {
                    cancelled.shown_over
                } else {
                    0
                };
                if target != 0
                    && !is_ours(target)
                    && !self.restore_revoked
                    && !self.session_restore_revoke.is_revoked()
                {
                    Some((
                        target,
                        cancelled.over_game || s.restore_over_game || s.full_screen_game.is_some(),
                    ))
                } else {
                    None
                }
            }
            Some(_) => None,
        };
        if let Some((target, over_game)) = repair {
            // `allow_none_until` is never granted on stale-reply repair (only at the final
            // hide check in `State::hide`).
            let _ =
                self.restore_target_foreground(target, over_game, None, cancelled.generation, 0, 0);
            info!(
                set,
                over_game,
                generation = cancelled.generation,
                "overlay: repaired stray foreground from cancelled helper reply"
            );
        }
    }

    /// The helper thread's foreground switch numbered `generation` is done (`set`: its
    /// `SetForegroundWindow` reported success). Never calls [`snip_win::take_foreground`]
    /// (`AttachThreadInput` to a busy game's thread) on the UI thread: checks EVERY foreground
    /// HWND observed by the worker first through the single guard, then checks the live
    /// foreground window. On a successful desktop `Show` reply, reuses that single fresh
    /// foreground sample so the desktop path makes exactly one foreground read.
    fn on_foreground_done(&mut self, generation: usize, set: bool) {
        let Some(p) = self
            .foreground_pending
            .take_if(|p| p.generation == generation)
        else {
            if let Some(pos) = self
                .cancelled_foreground
                .iter()
                .position(|c| c.generation == generation)
                && let Some(cancelled) = self.cancelled_foreground.remove(pos)
            {
                self.repair_cancelled_foreground(cancelled, set);
            }
            return;
        };
        let worker_reply = p.reply.take();
        if !p.over_game && p.purpose == ForegroundPurpose::Show {
            self.on_desktop_foreground_done(&p, set);
        } else {
            self.on_foreground_done_inner(&p, set, worker_reply);
        }
        self.recycle_take_reply(p.reply);
    }

    /// Ordinary desktop `Show` helper completion (`20f6f5e` behaviour): 1 foreground read and
    /// 0 `owns_window` lookups when the helper succeeded; inline `take_foreground` fallback if
    /// the helper did not put the overlay in front; restores `shown_over` if the session ended
    /// before the reply arrived. Strictly fenced by `session_id`.
    fn on_desktop_foreground_done(&mut self, p: &ForegroundPending, set: bool) {
        if p.session_id != self.current_session_id {
            return;
        }
        let waited_ms = snip_capture::ms(p.since.elapsed());
        if self.session.is_none() {
            let current = (self.foreground)();
            if self.is_overlay_hwnd(current)
                && p.shown_over != 0
                && !self.is_overlay_hwnd(p.shown_over)
            {
                (self.restore_foreground)(p.shown_over);
            }
            info!(
                waited_ms,
                set, "overlay: the session ended before the helper's foreground switch"
            );
            return;
        }
        if self
            .session
            .as_ref()
            .is_none_or(|s| s.activation != Activation::Focused)
        {
            return;
        }
        // In front already: the activation on its way gives the focus, no `SetFocus` here
        // (matching 20f6f5e: 1 foreground read, 0 `owns_window` lookups).
        let in_front = set && (self.foreground)() == p.target.0 as isize;
        let had_focus = in_front || (self.take_foreground)(p.target.0 as isize);
        if had_focus {
            (self.free_clip)();
        }
        let test_mode = self.test_mode;
        if let Some(s) = self.session.as_mut() {
            s.had_focus |= had_focus;
            if !had_focus && !test_mode {
                arm_shell_check(s, p.target);
            }
        }
        info!(
            waited_ms,
            set, had_focus, "overlay: foreground taken on the helper thread"
        );
    }

    fn on_foreground_done_inner(
        &mut self,
        p: &ForegroundPending,
        set: bool,
        worker_reply: Option<snip_win::ForegroundReply>,
    ) {
        if p.session_id != self.current_session_id {
            return;
        }
        let waited_ms = snip_capture::ms(p.since.elapsed());
        // Principle 2: the worker's reply is the single source of truth for what happened
        // during the job. ANY foreign observation cancels immediately with no result and
        // permanently revokes restore permission.
        if let Some(reply) = &worker_reply
            && self.reply_has_foreign(p.shown_over, true, &reply.observed)
        {
            self.pending_game_pointer = None;
            if p.purpose == ForegroundPurpose::Promote && !self.test_mode {
                for w in &self.windows {
                    set_no_activate(w.hwnd, true);
                }
            }
            if self.session.is_some() {
                info!(
                    waited_ms,
                    set,
                    observations = reply.observed.len(),
                    attempts = p.attempts,
                    "overlay: helper observed foreign foreground switch; cancelling"
                );
                self.cancel_foreign_loss();
            } else {
                self.revoke_all_restore();
            }
            return;
        }
        if self.verify_game_worker_slots() == WorkerSlotsStatus::Cancelled {
            if p.purpose == ForegroundPurpose::Promote && !self.test_mode {
                for w in &self.windows {
                    set_no_activate(w.hwnd, true);
                }
            }
            return;
        }
        if self.session_restore_revoke.is_revoked()
            && (p.over_game || p.purpose == ForegroundPurpose::Promote)
        {
            if self.session.is_some() {
                self.cancel_foreign_loss();
            } else {
                self.revoke_all_restore();
            }
            return;
        }
        let current = (self.foreground)();
        let status = self.bound_check_with(p.shown_over, current);
        if self.session.is_none() {
            if matches!(status, BoundForeground::Foreign(_))
                && p.session_id == self.current_session_id
            {
                self.revoke_all_restore();
                return;
            }
            let exit_restore_allowed = !self.restore_revoked
                && !self.session_restore_revoke.is_revoked()
                && self.exit.as_ref().is_none_or(|e| {
                    e.session.session_id == p.session_id && e.session.restore_allowed
                });
            if exit_restore_allowed
                && p.session_id == self.current_session_id
                && matches!(status, BoundForeground::Facet { overlay: true, .. })
                && p.shown_over != 0
                && !self.is_overlay_hwnd(p.shown_over)
            {
                let _ = self.restore_target_foreground(
                    p.shown_over,
                    p.over_game,
                    None,
                    p.generation,
                    0,
                    0,
                );
            }
            info!(
                waited_ms,
                set, "overlay: the session ended before the helper's foreground switch"
            );
            return;
        }
        match p.purpose {
            ForegroundPurpose::Show => {
                // Only a focused session takes the foreground: over a full-screen program it
                // would minimise it.
                if self
                    .session
                    .as_ref()
                    .is_none_or(|s| s.activation != Activation::Focused)
                {
                    return;
                }
                // In front already: the activation on its way gives the focus, no `SetFocus`
                // here (6 to 8 ms off the UI thread after the first frame; hands-on check
                // 2026-12-11).
                if matches!(status, BoundForeground::Facet { overlay: true, .. }) {
                    // Desktop path: reuse the single fresh `current` sample so desktop Show
                    // does only one foreground read (matching 20f6f5e:5354).
                    // Game path: re-verify live ownership before releasing clip and disabling
                    // hook Esc; if confirmation fails, keep hook Esc or cancel on foreign.
                    let live_fg = if p.over_game {
                        (self.foreground)()
                    } else {
                        current
                    };
                    if self.confirm_foreground_ownership_with(live_fg, Some(p.generation)) {
                        if p.over_game {
                            self.notify_routing_changed();
                        }
                        info!(
                            waited_ms,
                            set,
                            had_focus = true,
                            attempts = p.attempts,
                            "overlay: foreground taken on the helper thread"
                        );
                        self.replay_pending_game_pointer();
                        return;
                    }
                    if matches!(
                        self.bound_check_with(p.shown_over, live_fg),
                        BoundForeground::Foreign(_)
                    ) {
                        self.cancel_foreign_loss();
                    }
                    return;
                }
                if matches!(status, BoundForeground::Foreign(_)) {
                    info!(
                        waited_ms,
                        set,
                        attempts = p.attempts,
                        "overlay: foreground moved to another app during helper acquisition; cancelling"
                    );
                    self.cancel_foreign_loss();
                    return;
                }
                if p.attempts < FOREGROUND_HELPER_MAX_ATTEMPTS
                    && let BoundForeground::Game(game_hwnd) = status
                    && self.queue_foreground_on_helper(
                        p.target,
                        game_hwnd,
                        p.since,
                        p.attempts + 1,
                        ForegroundPurpose::Show,
                        p.over_game,
                    )
                {
                    info!(
                        waited_ms,
                        set,
                        attempt = p.attempts,
                        "overlay: retrying foreground on the helper thread"
                    );
                    return;
                }
                // Transient null/unknown foreground on a game Show keeps `had_focus = false`
                // and hook Esc active without adopting `0` or losing focus tracking.
                if p.over_game && matches!(status, BoundForeground::Unknown) {
                    info!(
                        waited_ms,
                        set,
                        had_focus = false,
                        attempts = p.attempts,
                        "overlay: null foreground on game helper reply; keeping hook Esc active"
                    );
                    return;
                }
                let over_game = if p.over_game
                    || self
                        .session
                        .as_ref()
                        .is_some_and(|s| s.restore_over_game || s.full_screen_game.is_some())
                {
                    true
                } else if let Some((open_fg, open_fs)) =
                    self.session.as_ref().map(|s| s.open_full_screen_app)
                    && open_fg != 0
                    && current == open_fg
                {
                    open_fs
                } else {
                    (self.full_screen_check)().is_some_and(|h| h == current)
                };
                // A clean final `Show` refusal (or immediate game reclaim after the final
                // attempt) over the bound game preserves any buffered pointer press across the
                // switch to hook input and replays it with the full session, expiry, slot, and
                // live foreground checks. Missing replies, foreign switches, and cancellations
                // still discard the buffer.
                let clean_show_refusal = p.over_game
                    && matches!(status, BoundForeground::Game(_))
                    && worker_reply.as_ref().is_some_and(|r| {
                        !r.observed.is_empty()
                            && !self.reply_has_foreign(p.shown_over, true, &r.observed)
                    });
                if over_game {
                    // Keep the original game HWND (`shown_over`), never adopting another app.
                    if clean_show_refusal {
                        self.fallback_to_unfocused_keeping_pointer();
                    } else {
                        self.fallback_to_unfocused();
                    }
                } else {
                    let test_mode = self.test_mode;
                    if let Some(s) = self.session.as_mut()
                        && !test_mode
                    {
                        arm_shell_check(s, p.target);
                    }
                }
                info!(
                    waited_ms,
                    set,
                    had_focus = false,
                    attempts = p.attempts,
                    over_game,
                    "overlay: foreground taken on the helper thread"
                );
                if over_game && clean_show_refusal {
                    self.replay_pending_game_pointer();
                }
            }
            ForegroundPurpose::Promote => {
                if self
                    .session
                    .as_ref()
                    .is_none_or(|s| s.activation != Activation::Unfocused)
                {
                    return;
                }
                match status {
                    BoundForeground::Facet { overlay: true, .. } => {
                        if self.finish_promote_succeeded(p.shown_over, Some(p.generation)) {
                            info!(
                                waited_ms,
                                set,
                                attempts = p.attempts,
                                "overlay: cursor-trap promotion took foreground on helper thread"
                            );
                        }
                    }
                    BoundForeground::Game(game_hwnd) => {
                        if p.attempts < FOREGROUND_HELPER_MAX_ATTEMPTS
                            && self.queue_foreground_on_helper(
                                p.target,
                                game_hwnd,
                                p.since,
                                p.attempts + 1,
                                ForegroundPurpose::Promote,
                                p.over_game,
                            )
                        {
                            info!(
                                waited_ms,
                                set,
                                attempt = p.attempts,
                                "overlay: retrying cursor-trap promotion on the helper thread"
                            );
                            return;
                        }
                        // Principle 3: refusal action runs ONLY on a final worker reply
                        // confirming the bound game owned foreground throughout with nothing
                        // foreign or unknown seen, immediately revalidated on the UI thread.
                        if let Some(refusal) =
                            self.validate_final_worker_refusal(p, worker_reply.as_ref())
                        {
                            self.finish_promote_refused(refusal);
                        } else {
                            self.recover_unfocused_after_uncertain_promote();
                        }
                    }
                    BoundForeground::Foreign(_) => {
                        if !self.test_mode {
                            for w in &self.windows {
                                set_no_activate(w.hwnd, true);
                            }
                        }
                        self.cancel_foreign_loss();
                    }
                    BoundForeground::Unknown | BoundForeground::Facet { overlay: false, .. } => {
                        self.recover_unfocused_after_uncertain_promote();
                    }
                }
            }
        }
    }

    /// Pre-hide check for a game session in `State::hide`: proves Facet owned the foreground
    /// immediately before `ShowWindow(SW_HIDE)` with live restore permission and no unresolved
    /// foreground job. Any `Foreign` observation permanently revokes restore immediately.
    pub(super) fn can_queue_hide_game_restore(
        &mut self,
        session: &mut Session,
        pre_hide_fg: isize,
    ) -> bool {
        if self.verify_game_worker_slots() != WorkerSlotsStatus::CleanAndReady {
            if self.restore_revoked || self.session_restore_revoke.is_revoked() {
                session.revoke_restore();
            }
            return false;
        }
        if self.restore_revoked
            || self.session_restore_revoke.is_revoked()
            || !session.restore_allowed
            || !session.had_focus
        {
            return false;
        }
        let target = session.shown_over;
        if target == 0 || self.is_overlay_hwnd(target) {
            return false;
        }
        #[cfg(any(debug_assertions, test))]
        let checks_before = self.bound_guard_checks.get();
        let status = self.bound_check_with(target, pre_hide_fg);
        #[cfg(any(debug_assertions, test))]
        debug_assert!(self.bound_guard_checks.get() > checks_before);
        match status {
            BoundForeground::Facet { overlay: true, .. } => true,
            BoundForeground::Foreign(_) => {
                session.revoke_restore();
                self.revoke_all_restore();
                false
            }
            BoundForeground::Game(_) => {
                session.shown_over = 0;
                false
            }
            BoundForeground::Unknown | BoundForeground::Facet { overlay: false, .. } => false,
        }
    }

    /// Post-hide final check for a game session in `State::hide`: called ONLY after
    /// [`State::can_queue_hide_game_restore`] proved Facet owned foreground immediately before
    /// `ShowWindow(SW_HIDE)` and all overlay windows have now been hidden.
    ///
    /// - `Foreign(_)`: revokes restore permanently and queues NO worker job.
    /// - `Game(_)`: Windows already restored the game; clears `shown_over` with no worker job.
    /// - `Unknown` (`0` produced by hiding our own foreground window) or `Facet { overlay: true }`:
    ///   queues the sole final hide restore carrying bounded `allow_none_until`.
    pub(super) fn finish_hide_game_restore(&mut self, session: &mut Session, after_fg: isize) {
        if self.verify_game_worker_slots() != WorkerSlotsStatus::CleanAndReady {
            if self.restore_revoked || self.session_restore_revoke.is_revoked() {
                session.revoke_restore();
            }
            return;
        }
        if self.restore_revoked
            || self.session_restore_revoke.is_revoked()
            || !session.restore_allowed
            || !session.had_focus
        {
            return;
        }
        let target = session.shown_over;
        if target == 0 || self.is_overlay_hwnd(target) {
            return;
        }
        match self.bound_check_with(target, after_fg) {
            BoundForeground::Unknown | BoundForeground::Facet { overlay: true, .. } => {
                self.restore_generation = self.restore_generation.wrapping_add(1).max(1);
                let restore_gen = self.restore_generation;
                let allow_none_until = Some(Instant::now() + RESTORE_ALLOW_NONE_WINDOW);
                let _ = self.restore_target_foreground(
                    target,
                    true,
                    allow_none_until,
                    0,
                    0,
                    restore_gen,
                );
            }
            BoundForeground::Foreign(_) => {
                session.revoke_restore();
                self.revoke_all_restore();
            }
            BoundForeground::Game(_) => {
                session.shown_over = 0;
            }
            BoundForeground::Facet { overlay: false, .. } => {}
        }
    }

    /// Restores foreground to `session.shown_over` if restore permission is still live, no
    /// foreground Take job is unresolved, Facet confirmed foreground ownership (`had_focus`),
    /// `shown_over` is a non-overlay window, and the single guard confirms our overlay
    /// currently owns `current` (`BoundForeground::Facet { overlay: true }`).
    ///
    /// For game sessions, `allow_none_until` is NEVER granted here (only at the post-hide
    /// final check in [`State::finish_hide_game_restore`]).
    pub(super) fn restore_foreground_if_ours_with(
        &mut self,
        session: &mut Session,
        hiding: bool,
        current: isize,
    ) -> bool {
        if !session.is_game_session() {
            // Ordinary desktop (20f6f5e): direct synchronous restore with zero game guard
            // lookups or worker-slot checks.
            if session.activation != Activation::Focused && !session.had_focus {
                return false;
            }
            let target = session.shown_over;
            if target == 0 || self.is_overlay_hwnd(target) {
                return false;
            }
            let still_ours = current == 0 || self.is_overlay_hwnd(current);
            if still_ours {
                session.shown_over = 0;
                (self.restore_foreground)(target);
            }
            return false;
        }
        if self.verify_game_worker_slots() != WorkerSlotsStatus::CleanAndReady {
            if self.restore_revoked || self.session_restore_revoke.is_revoked() {
                session.revoke_restore();
            }
            return false;
        }
        if self.restore_revoked
            || self.session_restore_revoke.is_revoked()
            || !session.restore_allowed
            || !session.had_focus
        {
            return false;
        }
        let target = session.shown_over;
        if target == 0 || self.is_overlay_hwnd(target) {
            return false;
        }
        #[cfg(any(debug_assertions, test))]
        let checks_before = self.bound_guard_checks.get();
        let status = self.bound_check_with(target, current);
        #[cfg(any(debug_assertions, test))]
        debug_assert!(self.bound_guard_checks.get() > checks_before);
        match status {
            BoundForeground::Facet { overlay: true, .. } => {}
            BoundForeground::Foreign(_) => {
                session.revoke_restore();
                self.revoke_all_restore();
                return false;
            }
            BoundForeground::Game(_) => {
                session.shown_over = 0;
                return false;
            }
            BoundForeground::Unknown | BoundForeground::Facet { overlay: false, .. } => {
                return false;
            }
        }
        self.restore_generation = self.restore_generation.wrapping_add(1).max(1);
        let restore_gen = self.restore_generation;
        let notify_hwnd = if hiding {
            0
        } else {
            self.windows.first().map_or(0, |w| w.hwnd.0 as isize)
        };
        if let Some(reply) =
            self.restore_target_foreground(target, true, None, 0, notify_hwnd, restore_gen)
        {
            if !hiding {
                self.exit_restore_pending = Some(PendingRestore {
                    generation: restore_gen,
                    session_id: session.session_id,
                    target,
                    reply,
                });
            }
            return hiding;
        }
        false
    }

    /// Reads foreground once and delegates to [`State::restore_foreground_if_ours_with`].
    pub(super) fn restore_foreground_if_ours(&mut self, session: &mut Session, hiding: bool) {
        if !session.is_game_session() {
            if session.activation != Activation::Focused && !session.had_focus {
                return;
            }
            let current = (self.foreground)();
            let _ = self.restore_foreground_if_ours_with(session, hiding, current);
            return;
        }
        if self.restore_revoked
            || self.session_restore_revoke.is_revoked()
            || !session.restore_allowed
            || !session.had_focus
        {
            return;
        }
        let current = (self.foreground)();
        let _ = self.restore_foreground_if_ours_with(session, hiding, current);
    }

    /// Non-committing recovery when a promotion cannot proceed or its reply is uncertain
    /// (missing reply, null foreground, failed enqueue): restores `WS_EX_NOACTIVATE`,
    /// re-arms `CursorTrap`, and keeps hook routing active so Esc keeps working.
    fn recover_unfocused_after_uncertain_promote(&mut self) {
        self.pending_game_pointer = None;
        if !self.test_mode {
            for w in &self.windows {
                set_no_activate(w.hwnd, true);
            }
        }
        if let Some(s) = self.session.as_mut() {
            s.cursor_trap = Some(cursor_trap::CursorTrap::new());
            s.had_focus = false;
        }
        self.start_cursor_trap_raw_input();
        self.notify_activation(Activation::Unfocused);
    }

    /// Breaks out of a foreground game's cursor lock without attaching to the game's input
    /// queue on the UI thread: verifies worker slots first, refuses if another game job is
    /// already in flight, validates foreground through the single guard (`bound_check`),
    /// clears `WS_EX_NOACTIVATE`, and routes foreground acquisition through the helper thread.
    /// Failed enqueue never runs the refusal action (stays safely unfocused with hook Esc).
    pub(super) fn promote_to_focused(&mut self) {
        match self.verify_game_worker_slots() {
            WorkerSlotsStatus::Cancelled => return,
            WorkerSlotsStatus::Unresolved => {
                if self.session.is_some()
                    && matches!(self.bound_check(), BoundForeground::Foreign(_))
                {
                    self.cancel_foreign_loss();
                }
                return;
            }
            WorkerSlotsStatus::CleanAndReady => {}
        }
        let Some((bar_window, shown_over, over_game, unverified_game)) = self
            .session
            .as_ref()
            .filter(|s| s.activation == Activation::Unfocused)
            .map(|s| {
                (
                    s.bar_window,
                    s.shown_over,
                    s.is_game_session(),
                    s.game_check_unverified && !s.restore_over_game,
                )
            })
        else {
            return;
        };
        if unverified_game {
            return;
        }
        let game_hwnd = match self.bound_check() {
            BoundForeground::Facet { overlay: true, .. } => {
                let _ = self.finish_promote_succeeded(shown_over, None);
                return;
            }
            BoundForeground::Foreign(_) => {
                self.cancel_foreign_loss();
                return;
            }
            BoundForeground::Unknown | BoundForeground::Facet { overlay: false, .. } => {
                return;
            }
            BoundForeground::Game(hwnd) => hwnd,
        };
        let Some(focus_window) = self
            .windows
            .get(bar_window)
            .or_else(|| self.windows.first())
            .map(|w| w.hwnd)
        else {
            self.recover_unfocused_after_uncertain_promote();
            return;
        };
        if let Some(s) = self.session.as_mut() {
            // Pause trap re-triggers while the helper request is in flight, and clear any
            // stale `had_focus` since foreground is currently on the game.
            s.cursor_trap = None;
            s.had_focus = false;
        }
        if !self.test_mode {
            for w in &self.windows {
                set_no_activate(w.hwnd, false);
            }
        }
        if !self.queue_foreground_on_helper(
            focus_window,
            game_hwnd,
            Instant::now(),
            1,
            ForegroundPurpose::Promote,
            over_game,
        ) {
            warn!(
                "overlay: could not enqueue promotion on helper; staying unfocused with hook keys"
            );
            self.recover_unfocused_after_uncertain_promote();
        }
    }

    /// Commits `Activation::Focused` after cursor-trap promotion ONLY if live overlay
    /// foreground ownership is confirmed via [`State::confirm_foreground_ownership_with`].
    fn finish_promote_succeeded(
        &mut self,
        shown_over: isize,
        take_generation: Option<usize>,
    ) -> bool {
        let live_fg = (self.foreground)();
        if !self.confirm_foreground_ownership_with(live_fg, take_generation) {
            if !self.test_mode {
                for w in &self.windows {
                    set_no_activate(w.hwnd, true);
                }
            }
            if matches!(
                self.bound_check_with(shown_over, live_fg),
                BoundForeground::Foreign(_)
            ) {
                self.cancel_foreign_loss();
            } else {
                self.recover_unfocused_after_uncertain_promote();
            }
            return false;
        }
        if let Some(s) = self.session.as_mut() {
            s.cursor_trap = None;
            if s.restore_allowed
                && shown_over != 0
                && !self.windows.iter().any(|w| w.hwnd.0 as isize == shown_over)
            {
                s.shown_over = shown_over;
            }
        }
        self.raw_input.remove();
        self.start_slow_pointer();
        self.set_activation(Activation::Focused);
        self.cursor_set.set(None);
        self.cursor_fresh.set(false);
        self.set_cursor();
        info!("overlay: pointer trapped by foreground app; taking focus");
        self.replay_pending_game_pointer();
        true
    }

    /// Runs the game refusal action (instant monitor Copy in screenshot mode, instant quiet
    /// Record in video mode, or non-committing Unfocused in Text extractor).
    ///
    /// Compile-time invariant: requires a [`RefusalToken`] that ONLY
    /// [`State::validate_final_worker_refusal`] can mint on a final `Promote` worker reply
    /// confirming the bound game owned foreground throughout with nothing foreign seen,
    /// immediately revalidated by one fresh UI read.
    fn finish_promote_refused(&mut self, refusal: RefusalToken) {
        // Something selected or drawn already: the keys still work, so nothing goes out
        // unasked or without the drawing.
        if self
            .session
            .as_ref()
            .is_some_and(|s| s.is_snip() && (s.selection.region().is_some() || has_work(s)))
        {
            self.recover_unfocused_after_uncertain_promote();
            return;
        }
        self.pending_game_pointer = None;
        let Some((bar_window, is_screenshot, is_video, fs_monitor)) = self
            .session
            .as_ref()
            .filter(|s| s.activation == Activation::Unfocused)
            .map(|s| {
                (
                    s.bar_window,
                    s.is_snip(),
                    s.is_recording(),
                    s.full_screen_game
                        .flatten()
                        .or_else(|| s.full_screen_app.flatten()),
                )
            })
        else {
            return;
        };
        if !self.test_mode {
            for w in &self.windows {
                set_no_activate(w.hwnd, true);
            }
        }
        let bounds = (self.pointer_now)()
            .and_then(|p| self.layout.monitor_at(p))
            .map(|m| m.bounds)
            .or(fs_monitor)
            .or_else(|| {
                self.windows
                    .get(bar_window)
                    .or_else(|| self.windows.first())
                    .map(|w| w.monitor.bounds)
            });
        if is_screenshot && let Some(bounds) = bounds {
            info!("overlay: pointer trapped and foreground refused; capturing monitor at once");
            self.finish_result(
                OverlayResult::Copy(Region::Rect(bounds), None),
                refusal.into_commit_token(),
            );
            return;
        }
        if is_video && let Some(bounds) = bounds {
            let monitors = self.layout.monitors().iter().map(|m| m.bounds).collect();
            let selection = crate::record_flow::RecordSelection::Zone {
                zone: bounds,
                monitors,
            };
            info!(
                "overlay: pointer trapped and foreground refused in video mode; recording monitor at once"
            );
            self.record_from_start_bar = false;
            self.record_bar_reveal_delay_ms = 0;
            self.record_quiet_game = true;
            self.record_countdown_override = Some(false);
            self.finish_instant_record(
                OverlayResult::Record(selection),
                refusal.into_commit_token(),
            );
            return;
        }
        drop(refusal);
        self.recover_unfocused_after_uncertain_promote();
        warn!("overlay: pointer trapped and foreground refused; staying unfocused with hook keys");
    }

    /// A tick of the shell surface's dismissal (see the `shell` module). The first one
    /// looks whether the overlay, refused the foreground, opened under a shell surface;
    /// if so, the overlay takes its keys from the hook meanwhile, and each tick does what
    /// [`dismiss_step`] says until the overlay is in front or the time is up.
    fn on_shell_timer(&mut self, hwnd: HWND) {
        let stop = || {
            // SAFETY: our own window's timer.
            let _ = unsafe { KillTimer(Some(hwnd), SHELL_TIMER) };
        };
        let foreground = (self.foreground)();
        let ours = self.windows.iter().any(|w| w.hwnd.0 as isize == foreground);
        let Some(s) = self.session.as_mut() else {
            stop();
            return;
        };
        let now = Instant::now();
        let mut notify_activation: Option<Activation> = None;
        let mut pending_surface = false;
        let mut d = match s.shell {
            ShellCheck::Idle => {
                if let Some(hold) = &s.shell_anim {
                    if hold.ready_to_release(now) {
                        s.shell_anim = None;
                        stop();
                    } else if let Some(ms) = hold.remaining_ms(now) {
                        // SAFETY: our own window; no callback, so WM_TIMER is posted to it.
                        if unsafe { SetTimer(Some(hwnd), SHELL_TIMER, ms, None) } == 0 {
                            s.shell_anim = None;
                            stop();
                        }
                    } else {
                        s.shell_anim = None;
                        stop();
                    }
                } else {
                    stop();
                }
                return;
            }
            ShellCheck::Pending { target } => {
                let surface = (!ours)
                    .then(|| snip_win::shell_surface_of(foreground))
                    .flatten();
                let Some(surface) = surface else {
                    let was_hidden = s.windows_hidden;
                    s.shell = ShellCheck::Idle;
                    s.shell_anim = None;
                    stop();
                    if was_hidden {
                        self.reveal_deferred_windows();
                        if !ours && !self.test_mode {
                            if let Some(fs_hwnd) = (self.full_screen_check)()
                                .filter(|&h| h != 0 && !self.is_app_hwnd(h))
                            {
                                self.adopt_game_window(fs_hwnd);
                                self.fallback_to_unfocused();
                                self.begin_shell_entrance(now);
                                return;
                            }
                            if snip_win::try_foreground(target).ours
                                && self.confirm_foreground_ownership(None)
                            {
                                if let Some(s) = self.session.as_mut()
                                    && s.activation != Activation::Focused
                                {
                                    s.activation = Activation::Focused;
                                    s.markup.enable_labels(true);
                                    notify_activation = Some(Activation::Focused);
                                }
                                self.begin_shell_entrance(now);
                                if let Some(activation) = notify_activation {
                                    self.notify_activation(activation);
                                }
                                return;
                            }
                        }
                    }
                    self.begin_shell_entrance(now);
                    if !ours {
                        // Refused the foreground over a non-shell window (e.g. an elevated
                        // app, or a launcher such as Raycast, whose UIAccess helper ranks
                        // above snip): hand keys to the hook right away instead of waiting
                        // for the next WATCH_TIMER tick. Such a launcher hides itself as the
                        // overlay shows and Windows hands the foreground to the window
                        // below, no switch of the user's: as after a shell surface, the
                        // handover's grace takes the foreground back instead of closing.
                        if let Some(s) = self.session.as_mut() {
                            s.handover = Some(Handover { target, since: now });
                        }
                        self.focus_moved(foreground, true);
                    }
                    return;
                };
                if !s.windows_hidden && s.shell_anim.is_none() {
                    s.shell_anim = snip_win::suppress_client_area_animation()
                        .map(ShellAnimHold::while_dismissing);
                }
                info!(
                    surface = surface.name(),
                    anim_suppressed = s.shell_anim.is_some(),
                    windows_hidden = s.windows_hidden,
                    "overlay: opened under a shell surface; dismissing it"
                );
                // Its keys come from the hook until it is in front ([`watch_step`]'s
                // KeysFromHook, at once).
                if s.activation != Activation::Unfocused {
                    s.activation = Activation::Unfocused;
                    s.markup.enable_labels(false);
                    notify_activation = Some(Activation::Unfocused);
                }
                s.shown_over = foreground;
                pending_surface = true;
                ShellDismiss {
                    surface,
                    target,
                    started: now,
                    escapes: 0,
                    last_escape: None,
                    focus_tries: 0,
                    last_try: None,
                    gone: None,
                }
            }
            ShellCheck::Running(d) => d,
        };
        let windows_hidden = s.windows_hidden;
        let shell = pending_surface
            || (!ours && foreground != 0 && snip_win::shell_surface_of(foreground).is_some());
        if !shell && d.gone.is_none() {
            d.gone = Some(now);
        }
        let view = DismissView {
            elapsed: now.saturating_duration_since(d.started),
            since_escape: d.last_escape.map(|t| now.saturating_duration_since(t)),
            escapes: d.escapes,
            focus_tries: d.focus_tries,
            since_gone: d.gone.map(|t| now.saturating_duration_since(t)),
            ours,
            shell,
            none: foreground == 0,
            modifiers: snip_win::shortcut_modifiers_held(),
        };
        let mut step = dismiss_step(view);
        if windows_hidden && step == DismissStep::TakeForeground && shell && view.modifiers {
            // Keep overlay windows hidden while shortcut modifiers are still held over the
            // shell surface; trying to focus a hidden window cannot succeed anyway.
            step = DismissStep::Wait;
        }
        match step {
            DismissStep::Wait | DismissStep::Done | DismissStep::GiveUp => {}
            DismissStep::TakeForeground => {
                if shell
                    && let Some(s) = self.session.as_mut()
                    && s.shell_anim.is_none()
                {
                    s.shell_anim = snip_win::suppress_client_area_animation()
                        .map(ShellAnimHold::while_dismissing);
                }
                if windows_hidden {
                    self.reveal_deferred_windows();
                }
                if let Some(fs_hwnd) =
                    (self.full_screen_check)().filter(|&h| h != 0 && !self.is_app_hwnd(h))
                {
                    self.adopt_game_window(fs_hwnd);
                    let (need_reveal, start_entrance) = if let Some(s) = self.session.as_mut() {
                        // Start/shell closed back to a full-screen game: update `shown_over`
                        // and restore policy from the dismissed shell surface to the game,
                        // finish dismissal at once, stop the 10 ms timer, and start the
                        // entrance with hook keys.
                        s.shell = ShellCheck::Idle;
                        s.shell_anim = None;
                        s.handover = None;
                        (
                            s.windows_hidden,
                            s.stage == Stage::Before || s.post_show_pending,
                        )
                    } else {
                        (false, false)
                    };
                    stop();
                    if need_reveal {
                        self.reveal_deferred_windows();
                    }
                    self.fallback_to_unfocused();
                    if start_entrance {
                        self.begin_shell_entrance(now);
                    }
                    info!(
                        surface = d.surface.name(),
                        at_ms = snip_capture::ms(now.saturating_duration_since(d.started)),
                        "overlay: shell surface dismissed back to a full-screen game; keeping hook keys"
                    );
                    return;
                }
                let t = snip_win::try_foreground(d.target);
                d.focus_tries += 1;
                d.last_try = Some(t);
                if t.ours {
                    step = DismissStep::Done;
                }
            }
            DismissStep::SendEscape => {
                if let Some(s) = self.session.as_mut()
                    && s.shell_anim.is_none()
                {
                    s.shell_anim = snip_win::suppress_client_area_animation()
                        .map(ShellAnimHold::while_dismissing);
                }
                if windows_hidden {
                    self.reveal_deferred_windows();
                }
                let after = snip_win::send_escape_to_shell(foreground);
                let sent = after.is_some();
                if sent {
                    d.escapes += 1;
                }
                if after.is_some_and(|a| a != foreground) {
                    // The foreground changed as the key went: it may have reached that
                    // window instead of the shell surface.
                    warn!(
                        "overlay: the foreground changed as the Esc for the shell surface was sent"
                    );
                }
                d.last_escape = Some(now);
                info!(
                    sent,
                    escapes = d.escapes,
                    at_ms = snip_capture::ms(now.saturating_duration_since(d.started)),
                    "overlay: Esc sent to the shell surface"
                );
            }
        }
        let ms = |t: Option<Instant>| {
            t.map(|t| snip_capture::ms(t.saturating_duration_since(d.started)))
        };
        let last = d.last_try;
        let mut start_entrance = false;
        let mut need_reveal = false;
        let shell_confirmed_focus =
            step == DismissStep::Done && self.confirm_foreground_ownership(None);
        let foreground_is_app = foreground != 0 && self.is_app_hwnd(foreground);
        if let Some(s) = self.session.as_mut() {
            match step {
                DismissStep::Done => {
                    if shell_confirmed_focus {
                        if s.activation != Activation::Focused {
                            s.activation = Activation::Focused;
                            s.markup.enable_labels(true);
                            notify_activation = Some(Activation::Focused);
                        }
                        s.cursor_trap = None;
                    }
                    s.shell = ShellCheck::Idle;
                    s.handover = Some(Handover {
                        target: d.target,
                        since: now,
                    });
                    need_reveal = s.windows_hidden;
                    start_entrance = s.stage == Stage::Before;
                    if let Some(hold) = s.shell_anim.as_mut() {
                        hold.settle_from(now);
                        let ms = hold.remaining_ms(now).unwrap_or(1);
                        // SAFETY: our own window; no callback, so WM_TIMER is posted to it.
                        if unsafe { SetTimer(Some(hwnd), SHELL_TIMER, ms, None) } == 0 {
                            s.shell_anim = None;
                            stop();
                        }
                    } else {
                        stop();
                    }
                    info!(
                        surface = d.surface.name(),
                        escapes = d.escapes,
                        focus_tries = d.focus_tries,
                        gone_ms = ms(d.gone),
                        in_front_ms = ms(Some(now)),
                        "overlay: the shell surface went; the overlay is in front with its keys"
                    );
                }
                DismissStep::GiveUp => {
                    // Stays over whatever is in front now, its keys from the hook, as before.
                    if foreground != 0 && !foreground_is_app {
                        s.shown_over = foreground;
                    }
                    s.shell = ShellCheck::Idle;
                    s.shell_anim = None;
                    need_reveal = s.windows_hidden;
                    start_entrance = s.stage == Stage::Before;
                    stop();
                    info!(
                        surface = d.surface.name(),
                        still_shell = shell,
                        escapes = d.escapes,
                        focus_tries = d.focus_tries,
                        attach_tried = last.map(|t| t.attach_tried),
                        attached = last.map(|t| t.attached),
                        set_foreground = last.map(|t| t.set),
                        gone_ms = ms(d.gone),
                        "overlay: the shell surface was not dismissed; its keys stay with the hook"
                    );
                }
                DismissStep::Wait | DismissStep::TakeForeground | DismissStep::SendEscape => {
                    if d.focus_tries == 1
                        && step == DismissStep::TakeForeground
                        && let Some(t) = last
                    {
                        info!(
                            attach_tried = t.attach_tried,
                            attached = t.attached,
                            set_foreground = t.set,
                            shell,
                            "overlay: taking the foreground under the shell surface failed"
                        );
                    }
                    s.shell = ShellCheck::Running(d);
                }
            }
        }
        if need_reveal {
            self.reveal_deferred_windows();
        }
        if start_entrance {
            self.begin_shell_entrance(now);
        }
        if let Some(activation) = notify_activation {
            self.notify_activation(activation);
        }
    }

    /// Shows overlay windows that were kept hidden while shortcut modifiers were held over a
    /// shell surface. Kept minimal so an immediate `Esc` goes right after `SetWindowPos`,
    /// with the frozen picture already in place behind the shell surface.
    fn reveal_deferred_windows(&mut self) {
        let Some(s) = self.session.as_mut() else {
            return;
        };
        if !s.windows_hidden {
            return;
        }
        s.windows_hidden = false;
        let times = s.deferred_times.take();
        let reveal = Instant::now();
        let mut show_error = None;
        if !self.test_mode {
            for w in &mut self.windows {
                set_ex_style(w.hwnd, false, false);
                let b = w.monitor.bounds;
                // SAFETY: our own window; shown without activating so Esc reaches the shell
                // surface immediately after.
                if let Err(e) = unsafe {
                    SetWindowPos(
                        w.hwnd,
                        Some(HWND_TOPMOST),
                        b.left,
                        b.top,
                        b.right - b.left,
                        b.bottom - b.top,
                        SWP_SHOWWINDOW | SWP_NOACTIVATE,
                    )
                } {
                    show_error = Some(e.code().0);
                }
            }
        }
        let paint_failed = self.windows.iter().any(|w| !w.picture_shown) && self.paint().is_err();
        if show_error.is_some() || paint_failed {
            tracing::warn!(show_error, paint_failed, "overlay: deferred reveal failed");
        } else if let Some((trigger, waiting)) = times {
            info!(
                modifier_wait_ms = snip_capture::ms(reveal.saturating_duration_since(waiting)),
                reveal_ms = snip_capture::ms(reveal.saturating_duration_since(trigger)),
                submit_ms = snip_capture::ms(trigger.elapsed()),
                "overlay: deferred reveal"
            );
        }
    }

    /// Starts the overlay's entrance once a shell surface has gone (or dismissal ended),
    /// unveiling the capture bar and dimming the whole screen together so the frozen shell
    /// surface never shows as a bright cutout that pops dark.
    fn begin_shell_entrance(&mut self, now: Instant) {
        let mut snap_dim = false;
        let mut run_post_show = false;
        {
            let Some(s) = self.session.as_mut() else {
                return;
            };
            if s.post_show_pending {
                s.post_show_pending = false;
                run_post_show = true;
            }
            if s.stage != Stage::Before {
                if !run_post_show {
                    return;
                }
            } else if s.animations {
                s.stage = Stage::Entering { since: now };
            } else {
                s.stage = Stage::Settled;
                snap_dim = true;
            }
        }
        if snap_dim {
            for w in &mut self.windows {
                if w.stack.set_dim(1.0).is_ok() {
                    w.commit_pending = true;
                }
            }
        }
        self.redraw();
        if run_post_show {
            // Rule 6: release any cursor clip ONLY through the single confirmed-ownership
            // path AFTER `self.redraw()`.
            if self.session.as_ref().is_some_and(|s| s.had_focus) {
                let _ = self.confirm_foreground_ownership(None);
            }
            let shape = self.set_cursor();
            self.shown_pointer = Some(shape);
            self.schedule_prepare_bars();
            self.start_slow_pointer();
            self.scan_hidden();
            self.boost_clock();
        }
    }

    /// The session boosts the compositor's clock until it is gone, its exit included
    /// ([`snip_render::ClockBoost`]: Dynamic Refresh Rate displays); asked once the first
    /// frame is up, off its path (about 0.1 ms).
    fn boost_clock(&mut self) {
        if let Some(s) = self.session.as_mut()
            && s.clock_boost.is_none()
        {
            s.clock_boost = snip_render::ClockBoost::start();
        }
    }

    /// Warms up the overlay bars and magnetic window rectangles: directly in tests, or via
    /// a posted message in live sessions so Frame 1 and immediate pointer input are never
    /// blocked by backdrop preparation.
    fn schedule_prepare_bars(&mut self) {
        if self.test_mode {
            if let Err(e) = self.prepare_bars() {
                info!("overlay: preparing the bars failed: {e}");
            }
            self.ensure_magnetic_rects();
            self.begin_hover();
        } else if let Some(first) = self.windows.first() {
            // SAFETY: posting to our own live window on this thread.
            let _ = unsafe {
                PostMessageW(
                    Some(first.hwnd),
                    WM_OVERLAY_PREPARE_BARS,
                    WPARAM(0),
                    LPARAM(0),
                )
            };
        }
    }

    /// Whether the pointer drives the picture: the selection is being dragged (made,
    /// moved, resized or drawn). Its frames then come on the frame signal only, at most
    /// one per refresh, with the pointer where it is then; moves never take the signal
    /// ([`present_decision`]). After a pause (the signal taken by a frame with nothing to
    /// paint) the next move presents at once.
    ///
    /// A press in Window or Full screen mode only picks what is under it and drags nothing
    /// ([`Selection::follows_pointer`]): it is never frame driven, and what it changes
    /// shows at once.
    ///
    /// A markup drag ([`Markup::drags`]: a stroke, a shape or blur drawn, moved, resized or
    /// turned, the eraser, a flyout's slider) is frame driven the same way: the pointer
    /// drives the picture just as much.
    fn frame_driven(&self) -> bool {
        self.session.as_ref().is_some_and(|s| match s.press {
            Some(Press::Selection) => s.selection.follows_pointer(),
            Some(Press::Markup) => s.markup.drags(),
            _ => false,
        })
    }

    /// Whether an active Window-mode hover animation late-latches its spring ticks so fast
    /// window sweeps sample the live pointer 2.0 ms before the compositor's refresh instead
    /// of at the very start of the interval.
    ///
    /// Returns `false` while a new highlight target is waiting to be painted (or before the
    /// first Window-mode highlight has been shown): highlight switches repaint a larger dirty
    /// area than ongoing spring ticks, so they must paint immediately with the full refresh
    /// interval of headroom rather than waiting until [`HOVER_LATCH_MARGIN`] before vblank.
    /// Only frames after which the pointer may change the target within [`HOVER_AHEAD`]
    /// ([`target_may_change`]): on the screen (session 10, 2026-12-11) that had no late frame
    /// mid-flight, as latching none, and a faster window sweep; latching every one was worst.
    /// Nor while the bars animate (a button's hover or press blend, a morph, a fade): those
    /// frames show time, not the pointer, so they paint at their frame signal, as every other
    /// animation does (screen session 13, 2026-12-11: 0 frames held against 68-83 latched).
    fn hover_latches(&self) -> bool {
        // Only once the pointer has moved: a frame held for a newer position of a still
        // pointer (as when the overlay appears under it and the highlight comes in) gains
        // nothing, and painting 2 ms before the compositor's frame made the entrance's
        // frames miss refreshes (`xtask smooth` 2026-12-11: signal to paint 2.5 ms, a missed
        // refresh in 38 of 49 entrances). Not during the entrance either: the compositor,
        // fading the dim in, takes a frame earlier than 2 ms before its own.
        let Some(watch) = self.hover_watch.as_ref().filter(|w| w.moved()) else {
            return false;
        };
        self.session.as_ref().is_some_and(|s| {
            !matches!(s.stage, Stage::Entering { .. })
                && s.press.is_none()
                && (s.selection.mode() == Mode::Window
                    || (self.zones_on(s)
                        && (self.zones_light == ZonesLight::Always || s.zones.following())))
                && !s.is_picker()
                && s.highlight_shown == Some(s.selection.hover_rect())
                && target_may_change(s.selection.hover_rect(), watch)
                && !s.motion.running_without_hint(Instant::now())
        })
    }

    /// Whether `Window::latch` may currently hold a frame until its timer fires.
    pub(super) fn latch_active(&self) -> bool {
        self.frame_driven() || self.hover_latches()
    }

    /// Margin before the compositor's next frame while a hover late-latches, if it does.
    fn latch_margin(&self) -> Option<Duration> {
        self.hover_latches().then_some(HOVER_LATCH_MARGIN)
    }

    /// Whether a drag's frame catches the pointer up when it is painted
    /// ([`State::catch_up_pointer`]), so the loop paints it before the messages waiting
    /// ([`paints_first`]). Not for ink: a point read now, added before the moves still
    /// queued, would put the stroke's points out of order.
    fn catches_up(&self) -> bool {
        self.frame_driven()
            && !self.session.as_ref().is_some_and(|s| {
                s.press == Some(Press::Markup)
                    && s.markup.inking()
                    && !s.ink.as_ref().is_some_and(|i| i.reads)
            })
    }

    /// After a press ends: a frame the drag left for its next frame signal is shown now,
    /// with the input as it is (a release that selected nothing changes the picture too).
    /// The release itself never waits for a frame.
    fn show_deferred(&mut self) {
        if self.session.is_some() && self.windows.iter().any(|w| w.stale) {
            self.redraw();
        }
    }

    /// Before a drag's frame: moves the selection to where the pointer is now, when it got
    /// there after the last move message (those waiting were handled just before).
    ///
    /// The same in Window mode with no button held, before the frame of a highlight change
    /// that waited for its window's frame signal ([`Window::deferred`]): the window under
    /// the pointer is looked up again where the pointer is now, so the frame shows the
    /// highlight for there (not over the bars, which take the pointer from the selection).
    fn catch_up_pointer(&mut self) {
        let hover_waits = self.session.as_ref().is_some_and(|s| {
            s.press.is_none() && matches!(s.selection.mode(), Mode::Window | Mode::Rectangle)
        }) && self.windows.iter().any(|w| w.deferred.is_some());
        if !self.catches_up() && !hover_waits {
            return;
        }
        let Some(p) = (self.pointer_now)() else {
            return;
        };
        let Some(s) = &mut self.session else { return };
        if s.press == Some(Press::Markup) {
            // A markup drag: the move goes where its moves go; ink takes the path up to
            // where the pointer is, which the moves still queued then add nothing to.
            if s.markup.inking() {
                self.add_ink(MovePoint { at: p, time: 0 }, true);
            } else if s.markup_at != Some(p) {
                self.handle_move(p, true);
            }
            return;
        }
        let still = if self.magnetic_edges
            && s.press == Some(Press::Selection)
            && s.selection.mode() == Mode::Rectangle
        {
            s.magnetic.last_raw == Some(p)
        } else {
            s.selection.pointer() == Some(p)
        };
        // Rectangle mode's zone is looked up as a move would.
        if hover_waits && !still && s.selection.mode() == Mode::Rectangle {
            self.handle_move(p, false);
            return;
        }
        if still || (hover_waits && over_controls(s, p)) {
            // Still: for the drag's log, to tell a pointer held still from a stall.
            if let Some(drag) = &mut s.drag
                && s.press == Some(Press::Selection)
            {
                let now = Instant::now();
                drag.pointer_still(now);
                s.prepare_drag_read(now);
            }
            return;
        }
        // A press that holds a lit zone lets it go here too, once it is a drag.
        let released = self.release_target(p);
        let Some(s) = &mut self.session else { return };
        let (effective, guides_changed) = if s.press == Some(Press::Selection) {
            self.magnetic_snap_point(p, SnapTrigger::Move)
        } else {
            (p, false)
        };
        let Some(s) = &mut self.session else { return };
        let outcome = s.selection.on_pointer(Pointer::Move(effective));
        s.note_window_hover();
        match outcome {
            Outcome::None if guides_changed || released => self.redraw(),
            other => self.apply(other),
        }
    }

    /// A message to one of the windows; then the slow pointer starts or ends as the
    /// overlay now is.
    fn handle(&mut self, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        #[cfg(feature = "test-hooks")]
        if msg == snip_win::overlay_probe::MESSAGE {
            return Some(LRESULT(self.probe(wp.0, lp.0) as isize));
        }
        if !matches!(msg, WM_SETCURSOR | WM_MOUSEMOVE) {
            self.cursor_fresh.set(false);
        }
        let result = self.handle_message(hwnd, msg, wp, lp);
        if !matches!(msg, WM_INPUT | WM_SETCURSOR | WM_NCHITTEST | WM_PAINT) {
            self.update_slow_pointer();
        }
        // Narrator, once a client asked: a release or a key's end says the size held back.
        if self.uia.served() {
            if uia_may_change(msg) {
                self.sync_uia(matches!(msg, WM_LBUTTONUP | WM_KEYUP | WM_SYSKEYUP));
            } else if msg == WM_MOUSEMOVE {
                self.sync_uia_move();
            }
        }
        result
    }

    fn begin_hover(&mut self) {
        self.begin_zones();
    }

    fn release_target(&mut self, p: Point) -> bool {
        self.let_go_zone(p)
    }

    fn hover_target(&mut self, p: Point) -> bool {
        self.hover_zone(p)
    }

    fn handle_message(&mut self, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        if let Some(s) = &mut self.session
            && let Some(effect) = crate::ime::message(hwnd, &mut s.markup, msg, wp, lp)
        {
            self.drawn(effect, false);
            return Some(LRESULT(0));
        }
        match msg {
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_GETOBJECT => return self.uia_object(hwnd, wp, lp),
            crate::uia::WM_UIA_ACT => {
                if let Some(act) = crate::uia::Act::of(wp.0) {
                    self.cancel_zone_shortcut();
                    self.uia_act(act, lp.0 as i32);
                }
                return Some(LRESULT(0));
            }
            // First: while slow, the pointer moves only as this is handled; while unfocused,
            // raw deltas detect a foreground game pinning the cursor. Windows answers it too
            // (it cleans up after the input).
            WM_INPUT => {
                self.on_raw_input_message(lp);
                return None;
            }
            // The slow pointer lets go for good in this Ctrl hold: the focus went, a mode
            // was cancelled (a dialog, a system menu), or the monitors' scale changed.
            WM_KILLFOCUS | WM_DPICHANGED => {
                self.cancel_zone_shortcut();
                if msg == WM_DPICHANGED {
                    snip_win::invalidate_monitors_cache();
                }
                self.suspend_slow();
                self.hide_key_tips();
                return None;
            }
            WM_CANCELMODE => {
                self.pending_game_pointer = None;
                self.cancel_zone_shortcut();
                self.suspend_slow();
                self.hide_key_tips();
                if self.session.as_ref().is_some_and(|s| s.press.is_some()) {
                    let at = self.lost_release_point();
                    self.on_lost_release(at);
                }
                return None;
            }
            WM_CAPTURECHANGED => {
                // Capture moved away from this window while a press/drag was active: end it
                // cleanly so the drag or button visual never sticks. Normal WM_LBUTTONUP
                // clears `s.press` before calling ReleaseCapture, so this is a no-op there.
                if lp.0 != hwnd.0 as isize {
                    self.pending_game_pointer = None;
                    if self.session.as_ref().is_some_and(|s| s.press.is_some()) {
                        let at = self.lost_release_point();
                        self.on_lost_release(at);
                    }
                }
                return None;
            }
            WM_CLOSE => {
                self.cancel_by(Cancel::WmClose);
                return Some(LRESULT(0));
            }
            WM_PAINT => {
                // SAFETY: our own window.
                unsafe {
                    let _ = ValidateRect(Some(hwnd), None);
                }
                self.redraw();
                return Some(LRESULT(0));
            }
            WM_SETTINGCHANGE
            | WM_SYSCOLORCHANGE
            | WM_DWMCOLORIZATIONCOLORCHANGED
            | WM_THEMECHANGED
            | WM_POWERBROADCAST => {
                self.system_look = None;
                if msg == WM_SETTINGCHANGE && self.session.is_some() {
                    let on = self
                        .animations_override
                        .unwrap_or_else(snip_win::animations_enabled);
                    self.refresh_motion(on);
                }
                // A contrast theme turned on, off or changed: the colours this process
                // paints with are read again here, never on the way to a frame.
                let contrast = snip_render::contrast::heard(msg, &mut self.contrast_seen);
                if contrast || matches!(msg, WM_SETTINGCHANGE | WM_THEMECHANGED) {
                    self.refresh_theme(snip_win::is_dark_mode(), contrast);
                }
                return None;
            }
            WM_DISPLAYCHANGE => {
                snip_win::invalidate_monitors_cache();
                self.suspend_slow();
                // A new rate, perhaps: the drags' refreshes are measured against it afresh.
                for w in &mut self.windows {
                    w.vblank.forget_rate();
                    w.refresh_hz = None;
                }
                self.cancel(CloseReason::DisplayChanged);
                return None;
            }
            // The overlay lost the activation (WA_INACTIVE), or the focus went to another
            // thread's window: gone to another program, the overlay cancels at once
            // Windows answers the rest.
            WM_ACTIVATE if wp.0 & 0xffff == WA_INACTIVE as usize => {
                self.suspend_slow();
                self.focus_moved((self.foreground)(), false);
                return None;
            }
            WM_ACTIVATEAPP if wp.0 == 0 => {
                self.suspend_slow();
                self.focus_moved((self.foreground)(), false);
                return None;
            }
            // Activated: Ctrl may have been let go while the overlay had no key messages.
            WM_ACTIVATE => {
                // Before `DefWindowProcW` gives the focus (1.5 to 6.7 ms in real use).
                self.entrance_pointer_first();
                self.mouse_ctrl = (self.ctrl_now)();
                self.sync_ctrl();
                return None;
            }
            WM_TIMER if wp.0 == WATCH_TIMER => {
                self.watch();
                return Some(LRESULT(0));
            }
            WM_TIMER if wp.0 == SHELL_TIMER => {
                self.on_shell_timer(hwnd);
                return Some(LRESULT(0));
            }
            WM_TIMER if wp.0 == FADE_TIMER => {
                self.on_fade_timer();
                return Some(LRESULT(0));
            }
            WM_TIMER if wp.0 == TOOLTIP_TIMER => {
                self.show_tip();
                return Some(LRESULT(0));
            }
            WM_TIMER if wp.0 == HINT_TIMER => {
                self.expire_hint(Instant::now());
                return Some(LRESULT(0));
            }
            WM_TIMER if wp.0 == LOUPE_TIMER => {
                self.on_loupe_timer(Instant::now());
                return Some(LRESULT(0));
            }
            WM_TIMER if wp.0 == zones::PANEL_TIMER => {
                // SAFETY: single shot on our own overlay window.
                let _ = unsafe { KillTimer(Some(hwnd), zones::PANEL_TIMER) };
                self.poll_panels();
                return Some(LRESULT(0));
            }
            WM_TIMER if wp.0 == EXTRACT_TIMER => {
                self.on_extract_timer();
                return Some(LRESULT(0));
            }
            WM_OVERLAY_CLEAN => {
                self.take_clean();
                return Some(LRESULT(0));
            }
            WM_OVERLAY_HIDDEN => {
                self.take_hidden();
                return Some(LRESULT(0));
            }
            WM_OVERLAY_BANNER => {
                self.take_banner();
                return Some(LRESULT(0));
            }
            WM_OVERLAY_FED_DOWN => {
                self.on_fed_down(hwnd, snip_win::unpack_point(lp.0));
                return Some(LRESULT(0));
            }
            WM_OVERLAY_FED_UP => {
                self.on_fed_up(snip_win::unpack_point(lp.0));
                return Some(LRESULT(0));
            }
            WM_OVERLAY_FED_MOVE => {
                self.on_fed_move();
                return Some(LRESULT(0));
            }
            WM_OVERLAY_PREPARE_BARS => {
                self.entrance_pointer_first();
                self.log_shown_pointer();
                if self.session.is_some() {
                    if let Err(e) = self.prepare_bars() {
                        info!("overlay: preparing the bars failed: {e}");
                    }
                    self.ensure_magnetic_rects();
                    self.begin_hover();
                }
                return Some(LRESULT(0));
            }
            WM_OVERLAY_ZONES => {
                let Some(s) = &self.session else {
                    return Some(LRESULT(0));
                };
                if s.session_id as usize != wp.0 {
                    return Some(LRESULT(0));
                }
                if matches!(s.magnetic.pixels, MagneticPixels::Reading(_)) {
                    // SAFETY: this is our own timer. take_zones re-arms it if
                    // the GPU or copy is still pending, including a failed post.
                    let _ = unsafe { KillTimer(Some(hwnd), zones::PANEL_TIMER) };
                }
                self.entrance_pointer_first();
                self.take_zones();
                return Some(LRESULT(0));
            }
            hug::WM_OVERLAY_HUGGED => {
                self.take_hug();
                return Some(LRESULT(0));
            }
            WM_OVERLAY_FOREGROUND => {
                self.on_foreground_done(wp.0, lp.0 != 0);
                return Some(LRESULT(0));
            }
            WM_OVERLAY_RESTORE_DONE => {
                self.on_restore_done(wp.0, lp.0 != 0);
                return Some(LRESULT(0));
            }
            _ => {}
        }
        self.session.as_ref()?;
        let origin = self.windows.iter().find(|w| w.hwnd == hwnd)?.monitor.bounds;
        let at = |lp: LPARAM| {
            let c = client_point(lp);
            Point {
                x: c.x + origin.left,
                y: c.y + origin.top,
            }
        };
        if matches!(msg, WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP) {
            self.mouse_shift = wp.0 & MK_SHIFT != 0;
        }
        if matches!(
            msg,
            WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MBUTTONDOWN
        ) && self
            .session
            .as_ref()
            .is_some_and(|s| s.activation == Activation::Unfocused)
        {
            log_unfocused_button(hwnd, msg);
        }
        // The user acts in the overlay: a focus loss from now on is theirs.
        if matches!(msg, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN)
            && let Some(s) = self.session.as_mut()
        {
            s.handover = None;
        }
        match msg {
            WM_SETCURSOR if (lp.0 & 0xffff) as u32 == HTCLIENT => {
                if self.set_cursor().is_some() {
                    self.cursor_fresh.set(true);
                }
                Some(LRESULT(1))
            }
            WM_MOUSEMOVE => {
                let ctrl = wp.0 & MK_CONTROL.0 as usize != 0;
                // A press taken from the notification banner is down though Windows says not.
                let held = wp.0 & MK_LBUTTON != 0 || self.fed_pressing();
                self.on_move_with_ctrl(at(lp), held, Some(ctrl));
                self.cursor_fresh.set(false);
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN => {
                // SAFETY: our own window, on its thread.
                unsafe { SetCapture(hwnd) };
                self.on_down(at(lp));
                Some(LRESULT(0))
            }
            WM_LBUTTONUP => {
                // The press ends before the capture: ReleaseCapture sends WM_CAPTURECHANGED.
                self.on_up(at(lp));
                // SAFETY: plain call; releasing a capture we do not hold does nothing.
                unsafe {
                    let _ = ReleaseCapture();
                }
                Some(LRESULT(0))
            }
            WM_RBUTTONDOWN => {
                self.on_right_down(at(lp));
                Some(LRESULT(0))
            }
            WM_MBUTTONDOWN => {
                self.on_middle_down(at(lp));
                Some(LRESULT(0))
            }
            // Swallowed: left to DefWindowProc, it would send WM_CONTEXTMENU.
            WM_RBUTTONUP => Some(LRESULT(0)),
            WM_CHAR
                if self
                    .session
                    .as_ref()
                    .is_some_and(|s| s.markup.editing_label() || s.markup.format_field()) =>
            {
                if let Some(s) = &mut self.session {
                    let effect = s.markup.label_char(wp.0 as u16);
                    self.drawn(effect, false);
                }
                Some(LRESULT(0))
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let vk = wp.0 as u16;
                // Bit 30 also covers a letter already down when the overlay opened.
                let repeat = lp.0 & (1 << 30) != 0;
                if is_ctrl(vk) {
                    if !repeat {
                        self.on_ctrl(true);
                    }
                } else if self.image_key(vk)
                    && (repeat || key_down(VK_MENU.0) || key_down(VK_LWIN.0) || key_down(VK_RWIN.0))
                {
                    // Alt with Ctrl can arrive as WM_KEYDOWN too.
                    self.cancel_zone_shortcut();
                }
                let typing = self
                    .session
                    .as_ref()
                    .is_some_and(|s| s.markup.editing_label() || s.markup.format_field());
                if is_alt(vk) && !typing {
                    self.on_alt_down(repeat);
                }
                // One press, one action: held on a menu row, Enter must not go on to copy
                // what the row selected.
                if repeat && !typing && (vk == VK_RETURN.0 || vk == VK_SPACE.0) {
                    return Some(LRESULT(0));
                }
                let mods = Mods {
                    ctrl: key_down(VK_CONTROL.0),
                    shift: key_down(VK_SHIFT.0),
                    alt: msg == WM_SYSKEYDOWN,
                };
                self.on_key(vk, mods).then_some(LRESULT(0))
            }
            // Only Ctrl's release matters (the lens while selecting); Windows answers it.
            // And Alt's: alone, it shows or hides the access keys' tips; answered then, so
            // Windows enters no menu mode.
            WM_KEYUP | WM_SYSKEYUP => {
                if is_ctrl(wp.0 as u16) {
                    self.on_ctrl(false);
                } else if is_shift(wp.0 as u16) {
                    self.cancel_zone_shortcut();
                }
                (is_alt(wp.0 as u16) && self.on_alt_up()).then_some(LRESULT(0))
            }
            // Alt+letter's character: the overlay has no menu to look it up in, so Windows
            // would only beep.
            WM_SYSCHAR => Some(LRESULT(0)),
            // Ctrl+wheel zooms the lens while it shows; the wheel alone steps a lit zone one
            // level larger or smaller.
            WM_MOUSEWHEEL => {
                let ctrl = wp.0 & MK_CONTROL.0 as usize != 0;
                self.on_wheel(snip_win::wheel_delta(wp.0), ctrl)
                    .then_some(LRESULT(0))
            }
            // The wheel taken from the program in front while open without the focus: as
            // `WM_MOUSEWHEEL`, Ctrl read now (no key messages come). Always answered: it
            // was swallowed for the overlay, so it goes nowhere else.
            WM_OVERLAY_WHEEL => {
                let ctrl = (self.ctrl_now)();
                self.on_wheel(snip_win::wheel_delta(wp.0), ctrl);
                Some(LRESULT(0))
            }
            WM_OVERLAY_HWHEEL | WM_MOUSEHWHEEL => {
                let ctrl = (msg == WM_MOUSEHWHEEL).then_some(wp.0 & MK_CONTROL.0 as usize != 0);
                if self.clear_zone_for_pointer(ctrl) {
                    self.redraw();
                }
                (msg == WM_OVERLAY_HWHEEL).then_some(LRESULT(0))
            }
            _ => None,
        }
    }

    /// A turn of the wheel, `delta` in Windows' wheel units: with Ctrl the lens's zoom,
    /// otherwise the zones' level ([`State::zone_wheel`]). True when taken.
    fn on_wheel(&mut self, delta: i32, ctrl: bool) -> bool {
        if self.needs_bound_guard() {
            self.dispatch_published_foreground_reply();
            if self.session.is_none() || (self.needs_bound_guard() && !self.guard_game_input(false))
            {
                return false;
            }
        }
        if self
            .session
            .as_mut()
            .is_some_and(|s| s.markup.format_wheel(delta))
        {
            self.hide_tip();
            self.redraw();
            return true;
        }
        if ctrl {
            let cleared = self.clear_zone_for_pointer(Some(true));
            let zoom = self.lens_zoom;
            let used = self.lens_wheel(delta);
            // A zoom change already painted the departing line.
            if cleared && self.lens_zoom == zoom {
                self.redraw();
            }
            used
        } else {
            self.cancel_zone_shortcut();
            self.zone_wheel(delta)
        }
    }

    /// Sets the pointer's shape for where it is (see [`pointer_shape`]) and returns it; `None`
    /// when the overlay is closed or the shape could not be loaded.
    fn set_cursor(&self) -> Option<Shape> {
        self.set_cursor_at((self.pointer_now)())
    }

    /// Sets the pointer's shape for `p` without re-querying `GetCursorPos`.
    fn set_cursor_at(&self, p: Option<Point>) -> Option<Shape> {
        let shape = self.shape_at(p)?;
        self.apply_cursor(shape)
    }

    /// Whether the first frame's selection can change the pointer's shape: Full Screen with
    /// a selection that stays (Quick markup, combined capture, Record's Start bar) selects
    /// the monitor under the pointer then, which brings its handles and its toolbar.
    fn first_frame_sets_shape(&self, mode: Mode) -> bool {
        mode == Mode::FullScreen
            && self.session.as_ref().is_some_and(|s| {
                s.keeps_selection() || matches!(s.mode, SessionMode::Record { .. })
            })
    }

    fn apply_cursor(&self, shape: Shape) -> Option<Shape> {
        let cursor = system_cursor(shape)?;
        (self.apply_system_cursor)(cursor);
        self.cursor_set.set(Some(shape));
        Some(shape)
    }

    /// The pointer's shape for where it is now, `None` when the overlay is closed.
    fn shape_here(&self) -> Option<Shape> {
        self.shape_at((self.pointer_now)())
    }

    /// Whether Scan text's (or Text extractor's) recognised words are currently shown and
    /// interactive on the overlay.
    fn words_interactive(&self, s: &Session) -> bool {
        !s.is_picker() && s.markup.scan_text_on() && (!s.is_extractor() || s.extraction.shown)
    }

    /// The recognised word under `p` (virtual-desktop pixels) when words are interactive and
    /// `p` is inside the selection, not over any control or QR chip.
    fn word_at_pointer(&self, s: &Session, p: Point) -> Option<snip_text::WordIndex> {
        if !self.words_interactive(s) || over_controls(s, p) || chip_at(s, p).is_some() {
            return None;
        }
        let bounds = s.selection.region().map(region_bounds)?;
        if !bounds.contains(p) {
            return None;
        }
        s.scan.shared.word_under(
            &self.text,
            PointF {
                x: p.x as f32,
                y: p.y as f32,
            },
        )
    }

    /// The pointer's shape at `p` (`None`: unknown), `None` when the overlay is closed.
    fn shape_at(&self, p: Option<Point>) -> Option<Shape> {
        use crate::markup::LabelCursor;
        let s = self.session.as_ref()?;
        if let Some(cursor) = s.markup.held_label_cursor() {
            return Some(match cursor {
                LabelCursor::Text => Shape::IBeam,
                LabelCursor::Handle(h) => pointer_shape(false, Some(h), false),
            });
        }
        let on_controls = p.is_some_and(|p| over_controls(s, p));
        let handle = if on_controls || s.is_picker() {
            None
        } else {
            p.and_then(|p| s.selection.handle_at(p))
        };
        // With a drawing tool the inside of the selection draws: the arrow shows where ink
        // lands (its tip). With something drawn the inside does not move: the arrow too.
        let locked = p.is_some_and(|p| locks_move(s, p));
        let selects_text = s.markup.scan_text_on();
        if !on_controls
            && s.markup.editing_label()
            && let Some(at) = p
            && let Some(grip) = s.markup.label_handle(PointF {
                x: at.x as f32 + 0.5,
                y: at.y as f32 + 0.5,
            })
        {
            return Some(pointer_shape(false, Some(grip), false));
        }
        if !selects_text
            && !on_controls
            && !s.is_recording()
            && handle == Some(Handle::Body)
            && s.markup.tools.tool() == snip_draw::Tool::Text
        {
            return Some(Shape::IBeam);
        }
        let handle = handle.filter(|h| {
            !(*h == Handle::Body
                && ((!s.is_recording() && (s.markup.drawing_tool() || selects_text)) || locked))
        });
        if handle.is_none() && !on_controls {
            let dragging_text = self.words_interactive(s) && s.markup.selecting_text();
            if dragging_text || p.is_some_and(|p| self.word_at_pointer(s, p).is_some()) {
                return Some(Shape::IBeam);
            }
        }
        let starts = p.is_some_and(|p| !on_controls && press_starts_selection(s, p));
        Some(pointer_shape(on_controls, handle, starts))
    }

    /// Sets the shape again after something changed under a pointer that may not move (the
    /// toolbar appears, the selection or the menu changes), when the pointer is on one of these
    /// windows and no button is held: WM_SETCURSOR only comes with the next mouse move. While
    /// a button is held, the shape stays as it was at the press, as with capture. When the
    /// shape for where the pointer is has not changed, nothing is asked of Windows: most
    /// redraws (a hover, an animation) leave it. Before the opening has set a shape there is
    /// none to refresh: it does so itself, once.
    fn refresh_cursor(&self) {
        let Some(s) = &self.session else { return };
        if s.press.is_some() || self.cursor_set.get().is_none() {
            return;
        }
        let Some(p) = s.last_pointer.or_else(self.pointer_now) else {
            return;
        };
        let Some(shape) = self.shape_at(Some(p)) else {
            return;
        };
        if self.cursor_set.get() == Some(shape) {
            return;
        }
        let under = (self.window_at)(p);
        if self.windows.iter().any(|w| w.hwnd == under) {
            self.apply_cursor(shape);
        }
    }

    /// The pointer moved to `p`; `button_down` is whether the main button is held (MK_LBUTTON).
    /// When its handling began is kept meanwhile ([`State::move_at`]), for the log of the
    /// frames it presents.
    ///
    /// In Window mode with no button held, the move is taken where the pointer is now (the
    /// message's position may be older than what the compositor's clock last read, and
    /// would bring back the highlight before it), and the pointer is watched on the
    /// compositor's clock from here while it keeps moving ([`State::watch_pointer`]).
    #[cfg(test)]
    fn on_move(&mut self, p: Point, button_down: bool) {
        self.on_move_with_ctrl(p, button_down, None);
    }

    /// [`State::on_move`] with the move's handling beginning at `now`.
    #[cfg(test)]
    fn on_move_at(&mut self, p: Point, button_down: bool, now: Instant) {
        self.on_move_handled(p, button_down, None, now);
    }

    fn on_move_with_ctrl(&mut self, p: Point, button_down: bool, msg_ctrl: Option<bool>) {
        self.on_move_handled(p, button_down, msg_ctrl, Instant::now());
    }

    fn on_move_handled(
        &mut self,
        p: Point,
        button_down: bool,
        msg_ctrl: Option<bool>,
        now: Instant,
    ) {
        if self.pending_game_pointer.is_some() {
            let stale = self.pending_game_pointer.as_ref().is_some_and(|buf| {
                self.session
                    .as_ref()
                    .is_none_or(|s| s.session_id != buf.session_id)
                    || buf.since.elapsed() > PENDING_GAME_POINTER_MAX_AGE
            });
            if stale {
                self.pending_game_pointer = None;
            } else {
                self.dispatch_published_foreground_reply();
                if self.session.is_none() {
                    return;
                }
                if self.pending_game_pointer.is_some() {
                    match self.verify_game_worker_slots() {
                        WorkerSlotsStatus::Cancelled => {
                            self.pending_game_pointer = None;
                            return;
                        }
                        WorkerSlotsStatus::CleanAndReady => {
                            self.replay_pending_game_pointer();
                            if self.session.is_none() {
                                return;
                            }
                        }
                        WorkerSlotsStatus::Unresolved => {
                            if matches!(self.bound_check(), BoundForeground::Foreign(_)) {
                                self.cancel_foreign_loss();
                                return;
                            }
                            if button_down {
                                if let Some(buf) = self.pending_game_pointer.as_mut()
                                    && buf.up.is_none()
                                {
                                    if buf.moves.len() < PENDING_GAME_POINTER_MAX_MOVES {
                                        buf.moves.push(p);
                                    } else if let Some(last) = buf.moves.last_mut() {
                                        *last = p;
                                    }
                                }
                            } else if self
                                .pending_game_pointer
                                .as_ref()
                                .is_some_and(|buf| buf.up.is_none())
                            {
                                self.pending_game_pointer = None;
                            }
                            return;
                        }
                    }
                }
            }
        }
        // An unfocused lens polls Ctrl directly. With the lens off or focus ours,
        // MK_CONTROL supplies Ctrl without a keyboard query on each move.
        let unfocused = self
            .session
            .as_ref()
            .is_some_and(|s| s.activation == Activation::Unfocused);
        if unfocused && self.selection_magnifier != MagnifierMode::Off {
            self.sync_ctrl();
        } else if let Some(ctrl) = msg_ctrl {
            self.mouse_ctrl = ctrl;
            if self.session.as_ref().is_some_and(|s| s.ctrl.held() != ctrl) {
                self.set_ctrl(ctrl, now);
            }
        } else {
            self.sync_ctrl();
        }
        // A game pinning the pointer snaps it back each frame: those moves are no pace's.
        let (warped, broke) = self
            .session
            .as_mut()
            .filter(|s| s.activation == Activation::Unfocused)
            .and_then(|s| s.cursor_trap.as_mut())
            .map_or((false, false), |trap| {
                let broke = trap.on_move(p, now);
                (trap.snapped_back(), broke)
            });
        if broke {
            self.trap_broken();
            if self.session.is_none() {
                return;
            }
        }
        self.move_at = Some(now);
        self.move_warped = warped;
        let before = self.session.as_ref().and_then(|s| s.last_pointer);
        let read = (!button_down && self.hovering())
            .then(|| (self.pointer_now)())
            .flatten();
        let p = read.unwrap_or(p);
        if !warped
            && before != Some(p)
            && let Some(s) = &mut self.session
        {
            s.zone_log.moved.get_or_insert(now);
        }
        self.handle_move(p, button_down);
        self.move_at = None;
        self.move_warped = false;
        let watch = read.is_some() && self.hovering();
        match (&mut self.hover_watch, watch) {
            (_, false) => self.hover_watch = None,
            (Some(watch), true) => watch.message(p, now),
            (None, true) => self.hover_watch = Some(PointerWatch::after(before, p, now)),
        }
    }

    /// Window mode, or the colour picker, with no button held: the highlight (or the
    /// picker's magnifier) follows the pointer. (The lens while selecting follows it by
    /// itself, [`State::lens_at`].)
    fn hovering(&self) -> bool {
        self.session.as_ref().is_some_and(|s| {
            s.press.is_none()
                && (s.selection.mode() == Mode::Window || s.is_picker() || self.zones_on(s))
        })
    }

    /// Whether the pointer is read at the compositor's next frame ([`State::watch_pointer`]).
    fn watching(&self) -> bool {
        self.hover_watch.is_some() && self.hovering()
    }

    /// Whether an ordinary desktop foreground switch is still waiting on its helper reply.
    fn desktop_foreground_pending(&self) -> bool {
        self.foreground_pending
            .as_ref()
            .is_some_and(|p| !p.over_game)
    }

    /// Whether entrance frame priority applies right now: always during a dim entrance
    /// (`Stage::Entering`), and during a key-opened picker's bar entrance once no ordinary
    /// desktop foreground switch is still pending (so a refused helper switch's reply and its
    /// synchronous `take_foreground` fallback are never delayed past an early Esc).
    fn entrance_priority(&self, now: Instant) -> bool {
        self.session.as_ref().is_some_and(|s| {
            matches!(s.stage, Stage::Entering { .. })
                || (s.picker_by_key()
                    && s.motion.bar_entering(now)
                    && !self.desktop_foreground_pending())
        })
    }

    fn entrance_paints_first_at(&self, now: Instant) -> bool {
        self.entrance_priority(now)
            && self.windows.iter().any(|w| w.stale && w.image.is_some())
            && !(self.input_waiting)()
    }

    /// Whether the entrance's next frame goes before the messages waiting: the dim rises,
    /// a window needs a frame for an animation and no input waits (input first, so its
    /// frame shows it, as at other times). Those messages (the foreground switch's answer
    /// and the activation it brings, the bars' warm-up, zones coming in, the hidden-window
    /// scan, timers) only made that frame late, as they made a drag's frames late before
    /// [`paints_first`] (`xtask smooth` 2026-12-11: entrances with a gap over 6.5 ms 34 and
    /// 28 of 49 this way, 32 and 36 without).
    fn entrance_paints_first(&self) -> bool {
        self.entrance_paints_first_at(Instant::now())
    }

    /// The overlay showed its first frame with the pointer at `cursor` (`now`): during the
    /// entrance the pointer is read at each of the compositor's frames from here
    /// ([`State::watch_pointer`]), and a turn of the loop woken by one paints a move before
    /// the messages waiting ([`paints_first`]), as after a move message. Without it the
    /// watch began with the first move message, whose turn handled the activation and the
    /// overlay's posted work before the frame. A still pointer ends the watch after
    /// [`crate::pointer_watch::STILL_FOR`] with nothing painted; it begins with no move
    /// ([`PointerWatch::moved`]), so no hover frame is late latched for it.
    fn watch_from_show(&mut self, cursor: Option<Point>, now: Instant) {
        let Some(p) = cursor else { return };
        let entering = self
            .session
            .as_ref()
            .is_some_and(|s| matches!(s.stage, Stage::Entering { .. }));
        if entering && self.hover_watch.is_none() && self.hovering() {
            self.hover_watch = Some(PointerWatch::after(Some(p), p, now));
        }
    }

    /// Before the activation (`WM_ACTIVATE`) or the overlay's own posted work (the bars'
    /// warm-up, zones coming in) during the entrance: a watched
    /// pointer is read now and a move shows at once where its window can take a frame
    /// ([`State::watch_pointer`]), and a frame a window waits for (the highlight's flight)
    /// is painted if its display can take it, so the work runs after that frame instead of
    /// before it. With nothing waiting, only the pointer is read. Not during a drag, whose
    /// frames come at the loop's frame signals only ([`State::frame_driven`]).
    pub(super) fn entrance_pointer_first(&mut self) {
        self.entrance_pointer_first_at(Instant::now());
    }

    fn entrance_pointer_first_at(&mut self, now: Instant) {
        if !self.entrance_priority(now) || self.frame_driven() {
            return;
        }
        if self.watching() {
            self.watch_pointer();
        }
        if !self.windows.iter().any(|w| w.stale && w.image.is_some()) {
            return;
        }
        let painted = self.paint_windows(
            Taker::Frame,
            |w| w.stale,
            // A window's first frame is the show's ([`State::first_visible_frame`]).
            |t, shown, taken, _| {
                if !shown {
                    Go::Wait
                } else if taken {
                    Go::Taken
                } else if t.frame_ready() {
                    Go::Ready
                } else {
                    Go::Wait
                }
            },
        );
        if painted.is_err() {
            self.cancel_by(Cancel::Broken("a frame failed to paint"));
        }
    }

    /// At a compositor frame while the pointer moves in Window mode: reads where it is and,
    /// when it moved since the last look or message, handles the move as a message would
    /// (a highlight change presents at once on a window that can take a frame; a move that
    /// changes nothing paints nothing). The watch ends once the pointer has stood still for
    /// [`crate::pointer_watch::STILL_FOR`].
    fn watch_pointer(&mut self) {
        if !self.hovering() {
            self.hover_watch = None;
            return;
        }
        let pointer = (self.pointer_now)();
        let now = Instant::now();
        let Some(watch) = &mut self.hover_watch else {
            return;
        };
        match watch.look(pointer, now) {
            Look::Moved(p) => {
                self.move_at = Some(now);
                self.move_by_clock = true;
                self.handle_move(p, false);
                self.move_at = None;
                self.move_by_clock = false;
            }
            Look::Still => {}
            Look::Done => self.hover_watch = None,
        }
    }

    fn handle_move(&mut self, p: Point, button_down: bool) {
        let mods = snip_draw::Mods {
            shift: self.mouse_shift,
        };
        let lens_before = self.lens_at();
        let Some(s) = &mut self.session else { return };
        s.last_pointer = Some(p);
        if s.press.is_some() && !button_down {
            // The release went elsewhere (the capture was lost, or the button came up over
            // another window): without this, the drag would follow the pointer with no button
            // held until the next click.
            self.on_lost_release(p);
            return;
        }
        if s.is_picker() {
            self.picker_move(p);
            return;
        }
        if s.press == Some(Press::Markup) {
            s.markup_at = Some(p);
            if s.markup.inking() && s.ink.is_some() {
                let time = (self.message_time)();
                self.add_ink(MovePoint { at: p, time }, false);
                return;
            }
            // A stroke, the slider or a press on a button: no hover meanwhile.
            match s
                .markup
                .route_pointer(&s.selection, p, PointerKind::Move, mods)
            {
                Route::ToTool(effect) => self.drawn(effect, false),
                Route::ToFlyout(ControlId::Thickness | ControlId::BlurStrength) => {
                    // The intensity restyles a selected blur: its pixels repaint.
                    let effect = s.markup.slide(p.x, &self.layout);
                    self.drawn(effect, true);
                }
                Route::ToText => self.select_words(p, false),
                _ => {}
            }
            return;
        }
        // A bar that is away takes no hover.
        let away = bar_away(s);
        let mut hover_changed = s.bar.hover((!away).then_some(p));
        hover_changed |= s.markup.hover(Some(p));
        // A QR chip's button looks hovered, unless a bar or the flyout lies over it.
        let chip_hover =
            (s.press.is_none() && !over_capture_bar(s, p) && !s.markup.over_controls(p))
                .then(|| chip_at(s, p).and_then(|(_, b)| b))
                .flatten();
        if chip_hover != s.scan.shared.chip_hover {
            s.scan.shared.chip_hover = chip_hover;
            hover_changed = true;
        }
        // The chip under the pointer outlines its code.
        let chip_over =
            (s.press.is_none() && !over_capture_bar(s, p) && !s.markup.over_controls(p))
                .then(|| shown_chips(s).iter().rposition(|c| c.rect.contains(p)))
                .flatten();
        if chip_over != s.scan.chip_over {
            s.scan.chip_over = chip_over;
            hover_changed = true;
        }
        let word_at = (s.press.is_none()
            && !s.is_picker()
            && s.markup.scan_text_on()
            && (!s.is_extractor() || s.extraction.shown)
            && !over_controls(s, p)
            && chip_over.is_none()
            && s.selection
                .region()
                .map(region_bounds)
                .is_some_and(|b| b.contains(p)))
        .then_some(PointF {
            x: p.x as f32,
            y: p.y as f32,
        });
        hover_changed |= s.scan.shared.hover(&self.text, word_at);
        let to_selection = match s.press {
            Some(Press::Selection) => true,
            Some(Press::Controls(_) | Press::Swallowed | Press::Markup | Press::Chip(_)) => false,
            None => !over_controls(s, p),
        };
        // Rectangle mode's zone under the pointer, before the selection takes the move: a
        // press that holds one lets it go once it is a drag.
        hover_changed |= self.hover_target(p);
        self.zones_to_snap();
        let Some(s) = &mut self.session else { return };
        let (effective, guides_changed) =
            if to_selection && s.press == Some(Press::Selection) && s.selection.zone().is_none() {
                self.magnetic_snap_point(p, SnapTrigger::Move)
            } else if s.press.is_none() {
                let allow = to_selection
                    && !s.is_picker()
                    && !holds_back(s, p)
                    && s.selection.mode() == Mode::Rectangle
                    && s.selection.zone().is_none()
                    && (s.selection.region().is_none() || s.selection.press_restarts(p));
                (p, self.magnetic_snap_hover(p, allow))
            } else {
                (p, false)
            };
        hover_changed |= guides_changed;
        let Some(s) = &mut self.session else { return };
        let outcome = if to_selection {
            let outcome = s.selection.on_pointer(Pointer::Move(effective));
            s.note_window_hover();
            outcome
        } else {
            Outcome::None
        };
        let pressed = s.press.is_some();
        if !pressed {
            hover_changed |= self.track_tip(Some(p));
        }
        // The lens while selecting follows the pointer, the drag at its pace: where it is,
        // where it was.
        self.pace_loupe(p);
        hover_changed |= self.lens_at() != lens_before;
        match outcome {
            Outcome::None if hover_changed => self.redraw(),
            other => self.apply(other),
        }
    }

    /// Adds to the stroke the pointer's positions up to `m` ([`InkTrail::take`]) and marks
    /// what they changed for the next frame.
    fn add_ink(&mut self, m: MovePoint, ahead: bool) {
        let mods = snip_draw::Mods {
            shift: self.mouse_shift,
        };
        let history = self.move_history;
        let Some(s) = &mut self.session else { return };
        let Some(ink) = &mut s.ink else { return };
        let mut effect = Effect::None;
        for &q in ink.take(m, ahead, history) {
            if let Route::ToTool(e) =
                s.markup
                    .route_pointer(&s.selection, q, PointerKind::Move, mods)
                && e != Effect::None
            {
                effect = e;
            }
        }
        self.drawn(effect, false);
    }

    fn on_down(&mut self, p: Point) {
        if self.needs_bound_guard() {
            self.dispatch_published_foreground_reply();
            if self.session.is_none() {
                return;
            }
            if self.needs_bound_guard() {
                match self.verify_game_worker_slots() {
                    WorkerSlotsStatus::Cancelled => return,
                    WorkerSlotsStatus::Unresolved => {
                        match self.bound_check() {
                            BoundForeground::Foreign(_) => {
                                self.cancel_foreign_loss();
                            }
                            BoundForeground::Facet { overlay: true, .. }
                            | BoundForeground::Game(_) => {
                                if let Some(session_id) =
                                    self.session.as_ref().map(|s| s.session_id)
                                {
                                    self.pending_game_pointer = Some(PendingGamePointer {
                                        session_id,
                                        since: Instant::now(),
                                        down: p,
                                        shift: self.mouse_shift,
                                        moves: Vec::new(),
                                        up: None,
                                    });
                                }
                            }
                            BoundForeground::Unknown
                            | BoundForeground::Facet { overlay: false, .. } => {
                                self.pending_game_pointer = None;
                            }
                        }
                        return;
                    }
                    WorkerSlotsStatus::CleanAndReady => {
                        if !self.guard_game_input(false) {
                            return;
                        }
                    }
                }
            }
        }
        self.pending_game_pointer = None;
        self.clear_zone_for_pointer(None);
        self.hide_tip();
        self.hide_hint();
        self.hide_key_tips();
        self.drop_toolbar_focus();
        let mods = snip_draw::Mods {
            shift: self.mouse_shift,
        };
        let Some(s) = &mut self.session else { return };
        s.last_pointer = Some(p);
        if s.markup.editing_label()
            && !s.markup.keeps_label(
                p,
                PointF {
                    x: p.x as f32 + 0.5,
                    y: p.y as f32 + 0.5,
                },
            )
        {
            let effect = s.markup.finish_label(true);
            self.drawn(effect, false);
        }
        let Some(s) = &mut self.session else { return };
        // Anything done after a start-over keeps it: Ctrl+Z no longer brings it back.
        s.start_over = None;
        if s.bar.menu_open() && !over_capture_bar(s, p) {
            s.bar.click(p);
            s.press = Some(Press::Swallowed);
            self.redraw();
            return;
        }
        // The text menu owns this press even over the capture bar or a
        // protected selection. Markup consumes outside presses to dismiss it.
        let caption_menu = s.markup.caption_menu_open();
        if !caption_menu && over_capture_bar(s, p) {
            let hit = s.bar.hit(p);
            s.press = Some(Press::Controls(hit));
            if let Some(id) = hit {
                press_look(&mut s.bar, id);
            }
            self.redraw();
            return;
        }
        // The colour picker: a click on the screen fixes the colour under it.
        if s.is_picker() {
            s.press = Some(Press::Swallowed);
            self.pick_at(p, self.mouse_shift);
            return;
        }
        // A QR chip, under the toolbar and its flyout: its buttons act on release.
        if !caption_menu
            && !s.markup.over_controls(p)
            && let Some((_, button)) = chip_at(s, p)
        {
            s.markup.close_flyout();
            s.press = Some(match button {
                Some(id) => {
                    chip_look(s, id, ControlState::Pressed);
                    Press::Chip(id)
                }
                None => Press::Swallowed,
            });
            self.redraw();
            return;
        }
        // With something drawn, a press that would start a new selection or move this one is
        // held back, and shows it.
        if !caption_menu && (holds_back(s, p) || locks_move(s, p)) {
            let what = if holds_back(s, p) {
                "outside"
            } else {
                "inside"
            };
            s.press = Some(Press::Swallowed);
            s.markup.close_flyout();
            self.held_back(p, what);
            return;
        }
        if !mods.shift
            && s.selection
                .region()
                .is_some_and(|r| region_bounds(r).contains(p))
        {
            s.markup
                .check_text_click(p, crate::markup::centre(p), &self.layout);
        }
        // Quick markup first: its toolbar and flyout, then a drawing tool inside the
        // selection; a handle, the outside and, without a tool, the inside go on to the
        // selection.
        let route = s
            .markup
            .route_pointer(&s.selection, p, PointerKind::Down, mods);
        if route != Route::ToSelection {
            s.press = Some(Press::Markup);
            s.markup_at = Some(p);
            s.ink = s.markup.inking().then(|| {
                InkTrail::new(MovePoint {
                    at: p,
                    time: (self.message_time)(),
                })
            });
            match route {
                Route::ToTool(effect) => self.drawn(effect, false),
                Route::ToToolbar(id) => {
                    if let Some(bar) = s.markup.shown_toolbar_mut() {
                        press_look(bar, id);
                    }
                    self.redraw();
                }
                Route::ToFlyout(id) => {
                    let mut effect = Effect::None;
                    if matches!(id, ControlId::Thickness | ControlId::BlurStrength) {
                        effect = s.markup.slide(p.x, &self.layout);
                    }
                    self.drawn(effect, true);
                }
                Route::ToText => self.select_words(p, true),
                Route::Swallowed | Route::ToSelection => self.redraw(),
            }
            return;
        }
        let Some(s) = &mut self.session else { return };
        // A press on a lit zone is a click until it moves: its start snaps only once it is a
        // drag ([`State::let_go_zone`]).
        let fresh_drag = s.selection.mode() == Mode::Rectangle
            && s.selection.zone().is_none()
            && (s.selection.region().is_none() || s.selection.press_restarts(p));
        if s.is_extractor() && self.text.enabled() {
            snip_ocr::prepare();
        }
        s.press = Some(Press::Selection);
        s.drag = Some(DragFrames::starting());
        let start_pt = if self.magnetic_edges && s.selection.mode() == Mode::Rectangle {
            if fresh_drag {
                self.magnetic_snap_start(p)
            } else {
                s.magnetic.gate.begin_drag(p, Instant::now());
                s.magnetic.guides = None;
                s.magnetic.hover_visual = None;
                s.magnetic.drag_visual = None;
                s.magnetic.last_raw = Some(p);
                if let Some(frozen) = s.frozen.as_ref() {
                    s.magnetic
                        .start_pixels(frozen, self.layout.virtual_bounds());
                }
                p
            }
        } else {
            p
        };
        self.press_zone(p);
        let Some(s) = &mut self.session else { return };
        let outcome = s.selection.on_pointer(Pointer::Down(start_pt));
        self.start_loupe_pace(p);
        self.reset_latches();
        self.apply(outcome);
    }

    fn on_up(&mut self, p: Point) {
        if self.needs_bound_guard() {
            self.dispatch_published_foreground_reply();
            if self.session.is_none() {
                return;
            }
            if self.pending_game_pointer.is_some() && self.needs_bound_guard() {
                let stale = self.pending_game_pointer.as_ref().is_some_and(|buf| {
                    self.session
                        .as_ref()
                        .is_none_or(|s| s.session_id != buf.session_id)
                        || buf.since.elapsed() > PENDING_GAME_POINTER_MAX_AGE
                });
                if stale {
                    self.pending_game_pointer = None;
                } else {
                    match self.verify_game_worker_slots() {
                        WorkerSlotsStatus::Cancelled => {
                            self.pending_game_pointer = None;
                            return;
                        }
                        WorkerSlotsStatus::CleanAndReady => {
                            self.replay_pending_game_pointer();
                            if self.session.is_none() {
                                return;
                            }
                        }
                        WorkerSlotsStatus::Unresolved => {
                            if matches!(self.bound_check(), BoundForeground::Foreign(_)) {
                                self.cancel_foreign_loss();
                                return;
                            }
                            if let Some(buf) = self.pending_game_pointer.as_mut() {
                                buf.up = Some(p);
                            }
                            return;
                        }
                    }
                }
            }
            if self.needs_bound_guard() && !self.guard_game_input(false) {
                return;
            }
        }
        let mods = snip_draw::Mods {
            shift: self.mouse_shift,
        };
        // A stroke first takes the path up to where it ends.
        let inking = self.session.as_ref().is_some_and(|s| {
            s.press == Some(Press::Markup) && s.markup.inking() && s.ink.is_some()
        });
        if inking {
            let time = (self.message_time)();
            self.add_ink(MovePoint { at: p, time }, false);
        }
        // A release past the drag threshold from a press on a lit zone is a drag; within
        // it, a zone remembered unseen at the press is taken as a lit one would be.
        self.release_target(p);
        self.take_unseen_zone(p);
        let Some(s) = &mut self.session else { return };
        s.ink = None;
        let press = s.press.take();
        if press.is_some() {
            flush_trace(&mut s.trace);
        }
        match press {
            Some(Press::Controls(pressed)) => {
                release_looks(&mut s.bar);
                if s.bar.hit(p) != pressed {
                    self.redraw();
                    return;
                }
                let response = s.bar.click(p);
                self.respond(response);
            }
            Some(Press::Markup) => {
                let route = s
                    .markup
                    .route_pointer(&s.selection, p, PointerKind::Up, mods);
                if let Some(bar) = s.markup.shown_toolbar_mut() {
                    release_looks(bar);
                }
                match route {
                    Route::ToTool(effect) => self.drawn(effect, true),
                    Route::ToToolbar(id) => match s.markup.click_toolbar(id, &self.layout) {
                        Some(effect) => {
                            // Made again for the new tool: the pointer is still on it.
                            s.markup.hover(Some(p));
                            self.drawn(effect, true);
                        }
                        // Copy, Save as, Discard.
                        None => self.activate_click(id, self.mouse_shift),
                    },
                    // The release may come with no move before it.
                    Route::ToFlyout(ControlId::Thickness | ControlId::BlurStrength) => {
                        let effect = s.markup.slide(p.x, &self.layout);
                        self.drawn(effect, true);
                    }
                    Route::ToFlyout(ControlId::TextMenu(item)) => {
                        s.markup.close_flyout();
                        self.text_menu_item(item);
                    }
                    Route::ToFlyout(ControlId::RemoveAllRedactions) => {
                        s.markup.close_flyout();
                        self.edit_redactions(|_, doc, _| remove_all_redactions(doc).into());
                    }
                    Route::ToFlyout(id) => {
                        let effect = s.markup.click_flyout(id, p, &self.layout);
                        s.markup.hover(Some(p));
                        self.drawn(effect, true);
                    }
                    // The moves selected the words.
                    Route::ToText => {}
                    Route::Swallowed | Route::ToSelection => self.redraw(),
                }
            }
            Some(Press::Selection) => {
                // A nudge's lens ends with the drag: on the selection that stands, the lens
                // shows only for the arrows' own moves of it.
                s.nudged_until = None;
                let (effective, _) = if s.selection.zone().is_some() {
                    (p, false)
                } else {
                    self.magnetic_snap_point(p, SnapTrigger::Release)
                };
                let Some(s) = &mut self.session else { return };
                s.magnetic.end_drag();
                s.markup
                    .route_pointer(&s.selection, effective, PointerKind::Up, mods);
                log_drag(s.drag.take());
                let outcome = release_selection(s, effective);
                self.reset_latches();
                self.drag_ended();
                self.apply(outcome);
                self.show_deferred();
            }
            Some(Press::Chip(id)) => {
                chip_look(s, id, ControlState::Normal);
                if chip_at(s, p).and_then(|(_, b)| b) == Some(id) {
                    self.click_chip(id);
                } else {
                    self.redraw();
                }
            }
            Some(Press::Swallowed) | None => {}
        }
    }

    /// Records an arrow-key nudge to `to`: suppresses magnetic snapping until the pointer
    /// moves at least [`snip_geometry::NUDGE_RELEASE_DIP`], and clears any visible guides.
    pub(super) fn magnetic_nudged(&mut self, to: Point) {
        if !self.magnetic_edges {
            return;
        }
        let had_guides = if let Some(s) = &mut self.session {
            s.magnetic.gate.on_nudge(to);
            s.magnetic.last_raw = Some(to);
            s.magnetic.drag_visual = None;
            s.magnetic.hover_visual = None;
            s.magnetic.guides.take().is_some()
        } else {
            false
        };
        if had_guides {
            self.redraw();
        }
    }

    /// Applies opt-in magnetic edge snapping to a selection drag or handle-resize pointer
    /// event at `raw`. Returns `(effective_point, guides_changed)`.
    ///
    /// Does nothing when `magnetic_edges` is off or outside `Mode::Rectangle`.
    fn magnetic_snap_point(&mut self, raw: Point, trigger: SnapTrigger) -> (Point, bool) {
        if !self.magnetic_edges {
            return (raw, false);
        }
        let on_release = trigger == SnapTrigger::Release;
        let now = Instant::now();
        let scale = self.layout.nearest(raw).scale_percent;
        let bounds = self.layout.virtual_bounds();
        let test_mode = self.test_mode;
        let magnifier_off = self.selection_magnifier == MagnifierMode::Off;
        let mouse_ctrl = self.mouse_ctrl;
        let Some(s) = &mut self.session else {
            return (raw, false);
        };
        if s.selection.mode() != Mode::Rectangle {
            let changed = s.magnetic.guides.take().is_some();
            return (raw, changed);
        }
        s.magnetic.last_raw = Some(raw);
        let ctrl_held = if magnifier_off {
            mouse_ctrl
        } else {
            s.ctrl.held()
        };
        match trigger {
            SnapTrigger::Move => s.magnetic.gate.record_move(raw, scale, now),
            SnapTrigger::Recheck | SnapTrigger::Release => {
                s.magnetic.gate.release_nudge_if_moved(raw, scale);
            }
        }
        if !s.magnetic.gate.allows_snap(ctrl_held, on_release, now) {
            let had_guides = s.magnetic.guides.take().is_some();
            s.magnetic.last_snapped = (None, None);
            if ctrl_held || on_release || !s.animations {
                let had_vis = s.magnetic.drag_visual.take().is_some();
                return (raw, had_guides || had_vis);
            }
            if let Some(vis) = &mut s.magnetic.drag_visual {
                vis.releasing = true;
                return (raw, true);
            }
            return (raw, had_guides);
        }
        let reach_px = dip_to_px(DRAG_SNAP_REACH_DIP, scale).max(1);
        let release_px = dip_to_px(DRAG_SNAP_RELEASE_DIP, scale).max(reach_px);
        let sample_len_px = dip_to_px(SAMPLE_LEN_DIP, scale).max(1);
        let dragging_anchor = s.selection.dragging_anchor();
        let adjusting = s.selection.adjusting_state();

        let (anchor, moving, x_span, y_span, moves_x, moves_y, guide_anchor, guide_corner_base) =
            if let Some(anchor) = dragging_anchor {
                let min = MIN_DRAG_PX.unsigned_abs();
                if anchor.x.abs_diff(raw.x) < min || anchor.y.abs_diff(raw.y) < min {
                    let keep_start_point = s.magnetic.guides.is_some_and(SnapGuides::is_point);
                    let changed = if keep_start_point {
                        false
                    } else {
                        s.magnetic.guides.take().is_some()
                    };
                    return (raw, changed);
                }
                let x_span = (anchor.y.min(raw.y), anchor.y.max(raw.y));
                let y_span = (anchor.x.min(raw.x), anchor.x.max(raw.x));
                (anchor, raw, x_span, y_span, true, true, anchor, raw)
            } else if let Some((handle, start, original)) = adjusting {
                if handle == Handle::Body {
                    let changed = s.magnetic.guides.take().is_some();
                    return (raw, changed);
                }
                let dx = raw.x.saturating_sub(start.x);
                let dy = raw.y.saturating_sub(start.y);
                let moves_w = matches!(handle, Handle::W | Handle::NW | Handle::SW);
                let moves_e = matches!(handle, Handle::E | Handle::NE | Handle::SE);
                let moves_n = matches!(handle, Handle::N | Handle::NW | Handle::NE);
                let moves_s = matches!(handle, Handle::S | Handle::SW | Handle::SE);
                let orig_r = original.right.saturating_sub(1);
                let orig_b = original.bottom.saturating_sub(1);
                let mx = if moves_w {
                    original.left.saturating_add(dx)
                } else if moves_e {
                    orig_r.saturating_add(dx)
                } else {
                    raw.x.clamp(original.left, orig_r)
                };
                let my = if moves_n {
                    original.top.saturating_add(dy)
                } else if moves_s {
                    orig_b.saturating_add(dy)
                } else {
                    raw.y.clamp(original.top, orig_b)
                };
                let ax = if moves_w { orig_r } else { original.left };
                let ay = if moves_n { orig_b } else { original.top };
                let x_span = if moves_n || moves_s {
                    (ay.min(my), ay.max(my))
                } else {
                    (original.top, orig_b)
                };
                let y_span = if moves_w || moves_e {
                    (ax.min(mx), ax.max(mx))
                } else {
                    (original.left, orig_r)
                };
                // For pure side-handle resizes (N/S or W/E), span the visual snap guide from one
                // corner of the snapped side to the other rather than stopping at the pointer's
                // mid-edge grab coordinate.
                let guide_corner_base = Point {
                    x: if moves_w || moves_e { mx } else { orig_r },
                    y: if moves_n || moves_s { my } else { orig_b },
                };
                (
                    Point { x: ax, y: ay },
                    Point { x: mx, y: my },
                    x_span,
                    y_span,
                    moves_w || moves_e,
                    moves_n || moves_s,
                    Point { x: ax, y: ay },
                    guide_corner_base,
                )
            } else {
                let changed = s.magnetic.guides.take().is_some();
                return (raw, changed);
            };

        let min = MIN_DRAG_PX.unsigned_abs();
        let prev_drag = s.magnetic.guides.filter(|g| !g.is_point());
        let keep_x = prev_drag
            .and_then(|g| g.x)
            .filter(|&x| moves_x && x.abs_diff(moving.x) <= release_px.unsigned_abs())
            .filter(|x| dragging_anchor.is_none() || x.abs_diff(anchor.x) >= min);
        let keep_y = prev_drag
            .and_then(|g| g.y)
            .filter(|&y| moves_y && y.abs_diff(moving.y) <= release_px.unsigned_abs())
            .filter(|y| dragging_anchor.is_none() || y.abs_diff(anchor.y) >= min);

        let (fresh_x, fresh_y) = if keep_x.is_some() && keep_y.is_some() {
            (None, None)
        } else {
            // Ensure pixel read-back is started lazily if not yet initiated.
            s.magnetic
                .ensure_window_rects(&self.layout, test_mode, self.snapshot_windows);
            if let Some(frozen) = s.frozen.as_ref() {
                s.magnetic.start_pixels(frozen, bounds);
            }
            s.magnetic.poll_pixels(test_mode);
            let origin = s.magnetic.origin;
            let luma = s.magnetic.ready_luma();
            // Only an axis the handle moves and no guide holds: the other's edge would be
            // thrown away below.
            let axes = SnapAxes {
                x: moves_x && keep_x.is_none(),
                y: moves_y && keep_y.is_none(),
            };
            #[cfg(test)]
            let axes = if s.magnetic.search_both {
                SnapAxes::BOTH
            } else {
                axes
            };
            let result = snap_edges_on(
                axes,
                anchor,
                moving,
                x_span,
                y_span,
                reach_px,
                sample_len_px,
                &s.magnetic.window_rects,
                |x, y| {
                    #[cfg(test)]
                    s.magnetic.samples.set(s.magnetic.samples.get() + 1);
                    let g = luma?;
                    g.sample(x.checked_sub(origin.x)?, y.checked_sub(origin.y)?)
                },
            );
            (result.x, result.y)
        };
        let sx = keep_x.or_else(|| {
            moves_x
                .then_some(fresh_x)
                .flatten()
                .filter(|x| dragging_anchor.is_none() || x.abs_diff(anchor.x) >= min)
        });
        let sy = keep_y.or_else(|| {
            moves_y
                .then_some(fresh_y)
                .flatten()
                .filter(|y| dragging_anchor.is_none() || y.abs_diff(anchor.y) >= min)
        });

        let effective = if dragging_anchor.is_some() {
            Point {
                x: sx.unwrap_or(raw.x),
                y: sy.unwrap_or(raw.y),
            }
        } else if let Some((handle, start, original)) = adjusting {
            let moves_w = matches!(handle, Handle::W | Handle::NW | Handle::SW);
            let moves_n = matches!(handle, Handle::N | Handle::NW | Handle::NE);
            let ex = match sx {
                Some(x) if moves_w => start.x.saturating_add(x.saturating_sub(original.left)),
                Some(x) => start
                    .x
                    .saturating_add(x.saturating_sub(original.right.saturating_sub(1))),
                None => raw.x,
            };
            let ey = match sy {
                Some(y) if moves_n => start.y.saturating_add(y.saturating_sub(original.top)),
                Some(y) => start
                    .y
                    .saturating_add(y.saturating_sub(original.bottom.saturating_sub(1))),
                None => raw.y,
            };
            Point { x: ex, y: ey }
        } else {
            raw
        };

        let new_guides = (!on_release && (sx.is_some() || sy.is_some())).then_some(SnapGuides {
            corner: Point {
                x: sx.unwrap_or(guide_corner_base.x),
                y: sy.unwrap_or(guide_corner_base.y),
            },
            anchor: guide_anchor,
            x: sx,
            y: sy,
            pulse: 0,
            fade: 255,
            pos_qpx: None,
            dir: [0, 0],
            tether: None,
        });
        let snapped_now = new_guides.map_or((None, None), |g| (g.x, g.y));
        let newly_locked = (snapped_now.0.is_some() && snapped_now.0 != s.magnetic.last_snapped.0)
            || (snapped_now.1.is_some() && snapped_now.1 != s.magnetic.last_snapped.1);
        if newly_locked {
            s.magnetic.pulse_since = Some(now);
        } else if new_guides.is_none() {
            s.magnetic.pulse_since = None;
        }
        s.magnetic.last_snapped = snapped_now;
        let mut changed = s.magnetic.guides != new_guides || newly_locked;
        s.magnetic.guides = new_guides;

        if let Some(g) = new_guides {
            match &mut s.magnetic.drag_visual {
                Some(vis) => {
                    vis.ghost = g;
                    vis.releasing = false;
                }
                None => {
                    s.magnetic.drag_visual = Some(DragVisual {
                        last_step: now,
                        presence: if s.animations { 0.0 } else { 1.0 },
                        ghost: g,
                        releasing: false,
                    });
                    changed = true;
                }
            }
        } else if on_release || !s.animations {
            changed |= s.magnetic.drag_visual.take().is_some();
        } else if let Some(vis) = &mut s.magnetic.drag_visual {
            vis.releasing = true;
            changed = true;
        }
        (effective, changed)
    }

    /// Updates the pre-drag start-corner snap viewfinder while hovering before clicking down.
    /// The native hardware cursor is never hidden; the viewfinder smoothly closes onto the
    /// detected corner/edge and dissolves out when moving away.
    fn magnetic_snap_hover(&mut self, raw: Point, allow: bool) -> bool {
        if !self.magnetic_edges {
            return false;
        }
        let now = Instant::now();
        let scale = self.layout.nearest(raw).scale_percent;
        let bounds = self.layout.virtual_bounds();
        let move_cursor = self.move_cursor;
        let test_mode = self.test_mode;
        let magnifier_off = self.selection_magnifier == MagnifierMode::Off;
        let mouse_ctrl = self.mouse_ctrl;
        let Some(s) = &mut self.session else {
            return false;
        };
        let ctrl_held = if magnifier_off {
            mouse_ctrl
        } else {
            s.ctrl.held()
        };
        if !allow || ctrl_held {
            let changed =
                s.magnetic.guides.take().is_some() | s.magnetic.hover_visual.take().is_some();
            if changed {
                s.magnetic.pulse_since = None;
                s.magnetic.last_snapped = (None, None);
            }
            s.magnetic.synthetic_move = None;
            s.magnetic.hover_gate.end_drag();
            return changed;
        }
        let is_synthetic = s.magnetic.synthetic_move.take() == Some(raw);
        if !is_synthetic {
            s.magnetic.hover_gate.record_move(raw, scale, now);
        }
        let rearm_px = dip_to_px(DETENT_REARM_DIP, scale).max(1);
        if let Some(dc) = s.magnetic.detented_corner
            && (dc.x.abs_diff(raw.x) > rearm_px.unsigned_abs()
                || dc.y.abs_diff(raw.y) > rearm_px.unsigned_abs())
        {
            s.magnetic.detented_corner = None;
        }
        let fast = !is_synthetic
            && s.magnetic
                .hover_gate
                .speed_dip_per_s(now)
                .is_some_and(|v| v > HOVER_SNAP_SPEED_DIP_PER_S);
        if fast {
            let had_lock = s.magnetic.guides.take().is_some();
            s.magnetic.last_snapped = (None, None);
            if let Some(vis) = &mut s.magnetic.hover_visual {
                vis.releasing = true;
                return true;
            }
            return had_lock;
        }

        s.magnetic
            .ensure_window_rects(&self.layout, test_mode, self.snapshot_windows);
        if let Some(frozen) = s.frozen.as_ref() {
            s.magnetic.start_pixels(frozen, bounds);
        }
        s.magnetic.poll_pixels(test_mode);
        let acquire_px = dip_to_px(START_SNAP_REACH_DIP, scale).max(1);
        let guides = s.magnetic.start_guides(raw, scale, acquire_px);
        let (sx, sy) = (guides.x, guides.y);
        let snapped_pt = guides.corner;
        let new_guides = (sx.is_some() || sy.is_some()).then_some(guides);
        let snapped_now = (sx, sy);
        let newly_locked = (snapped_now.0.is_some() && snapped_now.0 != s.magnetic.last_snapped.0)
            || (snapped_now.1.is_some() && snapped_now.1 != s.magnetic.last_snapped.1);
        if newly_locked {
            s.magnetic.pulse_since = Some(now);
        }
        s.magnetic.last_snapped = snapped_now;

        let mut changed = s.magnetic.guides != new_guides || newly_locked;
        s.magnetic.guides = new_guides;

        // One-shot magnetic corner detent: when aiming slowly into a true 2-axis corner, pull
        // the real hardware crosshair onto that exact corner pixel ONCE so clicking nails it
        // cleanly. Never fires a second time for the same corner until the pointer moves past
        // `DETENT_REARM_DIP` away, so moving off the corner stays 100% free with zero fighting.
        let mut detent_to: Option<Point> = None;
        if sx.is_some()
            && sy.is_some()
            && snapped_pt != raw
            && s.activation == Activation::Focused
            && s.magnetic.detented_corner != Some(snapped_pt)
            && s.magnetic
                .last_detent
                .is_none_or(|t| now.saturating_duration_since(t) >= DETENT_COOLDOWN)
            && snapped_pt.x.abs_diff(raw.x) <= acquire_px.unsigned_abs()
            && snapped_pt.y.abs_diff(raw.y) <= acquire_px.unsigned_abs()
        {
            s.magnetic.detented_corner = Some(snapped_pt);
            s.magnetic.last_detent = Some(now);
            s.magnetic.synthetic_move = Some(snapped_pt);
            s.magnetic.hover_gate.begin_drag(snapped_pt, now);
            s.last_pointer = Some(snapped_pt);
            detent_to = Some(snapped_pt);
        }

        if let Some(g) = new_guides {
            match &mut s.magnetic.hover_visual {
                Some(vis) => {
                    vis.ghost = g;
                    // A locked axis flies to its new target, an unlocked one stays on the
                    // pointer 1:1 with zero lag.
                    vis.flight
                        .aim(g.corner, (g.x.is_some(), g.y.is_some()), now);
                    vis.releasing = false;
                    changed = true;
                }
                None => {
                    s.magnetic.hover_visual = Some(HoverVisual {
                        pos: PointF {
                            x: snapped_pt.x as f32,
                            y: snapped_pt.y as f32,
                        },
                        flight: Flight::new(snapped_pt, now),
                        last_step: now,
                        presence: if s.animations { 0.0 } else { 1.0 },
                        ghost: g,
                        releasing: false,
                    });
                    changed = true;
                }
            }
        } else if let Some(vis) = &mut s.magnetic.hover_visual {
            if s.animations {
                vis.releasing = true;
                changed = true;
            } else {
                s.magnetic.hover_visual = None;
                changed = true;
            }
        }
        if let Some(pt) = detent_to {
            move_cursor(pt);
            self.slow.gain.forget();
        }
        changed
    }

    /// Snaps the initial mouse-down anchor of a fresh rectangle selection when magnetic edges
    /// are enabled and Ctrl is not held, initializing drag gate state for the ensuing drag.
    fn magnetic_snap_start(&mut self, raw: Point) -> Point {
        let snapped_pt = self.snap_start_corner(raw);
        if let Some(s) = &mut self.session {
            s.magnetic.gate.begin_drag(snapped_pt, Instant::now());
            s.magnetic.last_raw = Some(raw);
        }
        snapped_pt
    }

    /// Where a fresh rectangle's start corner at `raw` snaps to (`raw` itself with Ctrl
    /// held), its point guides set; the drag gate is left as it is. A press that held a lit
    /// zone takes it too once it turns into a drag ([`State::let_go_zone`]).
    pub(super) fn snap_start_corner(&mut self, raw: Point) -> Point {
        let scale = self.layout.nearest(raw).scale_percent;
        let bounds = self.layout.virtual_bounds();
        let ctrl_now = (self.ctrl_now)();
        self.mouse_ctrl = ctrl_now;
        let test_mode = self.test_mode;
        let Some(s) = &mut self.session else {
            return raw;
        };
        s.magnetic.hover_visual = None;
        s.magnetic.drag_visual = None;
        s.magnetic.synthetic_move = None;
        s.magnetic.hover_gate.end_drag();
        s.magnetic
            .ensure_window_rects(&self.layout, test_mode, self.snapshot_windows);
        if let Some(frozen) = s.frozen.as_ref() {
            s.magnetic.start_pixels(frozen, bounds);
        }
        let ctrl_held = ctrl_now || s.ctrl.held();
        if ctrl_held {
            s.magnetic.guides = None;
            s.magnetic.pulse_since = None;
            s.magnetic.last_snapped = (None, None);
            raw
        } else {
            // Poll without blocking the UI thread in live sessions (already finished if the
            // pointer hovered first); wait synchronously only in deterministic tests.
            s.magnetic.poll_pixels(test_mode);
            let acquire_px = dip_to_px(START_SNAP_REACH_DIP, scale).max(1);
            let guides = s.magnetic.start_guides(raw, scale, acquire_px);
            let (sx, sy) = (guides.x, guides.y);
            s.magnetic.guides = (sx.is_some() || sy.is_some()).then_some(guides);
            s.magnetic.last_snapped = (sx, sy);
            guides.corner
        }
    }

    /// Re-evaluates magnetic snapping at the last raw drag point (e.g. when Ctrl is pressed
    /// or released mid-drag or while hovering without moving the mouse), so the selection edge
    /// or start-corner preview releases from or lands on a border immediately.
    pub(super) fn refresh_magnetic_drag(&mut self) {
        if !self.magnetic_edges {
            return;
        }
        let (dragging, last_pointer) = match self.session.as_ref() {
            Some(s) if !s.is_picker() && s.selection.mode() == Mode::Rectangle => (
                (s.press == Some(Press::Selection))
                    .then_some(s.magnetic.last_raw)
                    .flatten(),
                (s.press.is_none()).then_some(s.last_pointer).flatten(),
            ),
            _ => return,
        };
        if let Some(raw) = dragging {
            let (effective, guides_changed) = self.magnetic_snap_point(raw, SnapTrigger::Recheck);
            let Some(s) = &mut self.session else { return };
            let outcome = s.selection.on_pointer(Pointer::Move(effective));
            match outcome {
                Outcome::None if guides_changed => self.redraw(),
                other => self.apply(other),
            }
        } else if let Some(p) = last_pointer {
            let allow = self.session.as_ref().is_some_and(|s| {
                !s.is_picker()
                    && !over_controls(s, p)
                    && !holds_back(s, p)
                    && (s.selection.region().is_none() || s.selection.press_restarts(p))
            });
            if self.magnetic_snap_hover(p, allow) {
                self.redraw();
            }
        }
    }

    /// The drawing may have changed (`effect`, from Quick markup): what it changed is
    /// marked on every window for its next frame, Undo and Redo follow the history, and the
    /// windows repaint when anything shows differently (always with `repaint`: the toolbar
    /// or a flyout changed too).
    fn drawn(&mut self, effect: Effect, repaint: bool) {
        let Some(s) = &mut self.session else { return };
        if effect == Effect::Changed {
            s.markup.refresh_toolbar();
        }
        let dirty = s.markup.take_dirty_parts();
        for w in &mut self.windows {
            for &d in dirty.as_slice() {
                add_part(&mut w.drawing_dirty, d, snip_draw::CHANGED_PARTS);
            }
        }
        let changed = !dirty.as_slice().is_empty();
        drop(dirty);
        let caption = s.markup.take_caption_copy();
        if repaint || effect != Effect::None || changed {
            self.redraw();
        }
        if let Some(text) = caption {
            self.copy_in_place(&text, scan::Confirmation::Caption);
        }
    }

    /// The standing selection goes out as `result` with what is drawn on it. The drawing
    /// is taken only once the capture may go: refused (the program behind is changing),
    /// it stays on the overlay for the next try.
    fn commit_selection(
        &mut self,
        region: Region,
        result: impl FnOnce(Region, Option<Document>) -> OverlayResult,
    ) {
        if let Some(token) = self.guard_commit_result()
            && let Some(s) = &mut self.session
        {
            let drawing = capture_drawing(s);
            self.finish_result(result(region, drawing), token);
        }
    }

    /// The right button went down at `p`: in Rectangle and Freeform modes the selection, the
    /// toolbar and any drag of the selection under way go, as when the overlay opened; the
    /// overlay stays open ([`Selection::clear`]). The left button's release then does
    /// nothing. A resize with ink returns to its starting rectangle with the drawing intact.
    /// Otherwise, with something drawn, it takes a second right-click while the first one's
    /// hint shows ([`State::feedback`]), or one while a held-back press's hint does. During
    /// a stroke it drops the stroke. On the bar or the toolbar, while the menu is open, and
    /// during a press on them, it does nothing: they take only the main button.
    fn on_right_down(&mut self, p: Point) {
        self.pending_game_pointer = None;
        if self.needs_bound_guard() {
            self.dispatch_published_foreground_reply();
            if self.session.is_none() || (self.needs_bound_guard() && !self.guard_game_input(false))
            {
                return;
            }
        }
        self.cancel_zone_shortcut();
        self.hide_key_tips();
        let Some(s) = &mut self.session else { return };
        if s.press.is_none()
            && !s.is_picker()
            && !over_capture_bar(s, p)
            && let Some(region) = s.selection.region()
            && let Some(effect) = s.markup.caption_context(
                p,
                crate::markup::centre(p),
                region_bounds(region),
                &self.layout,
                Some(s.bar.rect),
            )
        {
            s.flyout_focus = None;
            self.hide_tip();
            self.drawn(effect, true);
            return;
        }
        if s.markup.editing_label() {
            return;
        }
        // The selection waits unseen while the colour picker is open.
        if s.is_picker() {
            return;
        }
        match s.press {
            Some(Press::Selection) => {
                if s.is_snip()
                    && s.markup.has_drawing()
                    && let Some((handle, start, _)) = s.selection.adjusting_state()
                    && handle != Handle::Body
                {
                    // End at the press origin, bypassing magnetic snap on the real release.
                    // This restores the original rectangle without touching the drawing.
                    self.hide_hint();
                    self.on_lost_release(start);
                    return;
                }
            }
            Some(Press::Markup) => {
                if s.markup.holds_tool() {
                    let effect = s.markup.cancel();
                    self.drawn(effect, false);
                }
                return;
            }
            None if !s.bar.menu_open() && !over_controls(s, p) => {}
            Some(Press::Controls(_) | Press::Swallowed | Press::Chip(_)) | None => return,
        }
        // In Scan text mode, on a redaction or a word it opens the text menu;
        // elsewhere it starts over as below.
        if s.press.is_none() && self.open_text_menu(p) {
            return;
        }
        let Some(s) = &mut self.session else { return };
        // With something drawn or words found, the first right-click only asks for a second
        // one, so a lone right-click can't lose the work.
        // TODO: observe whether Snipping Tool does the same.
        let starts_over = matches!(s.selection.mode(), Mode::Rectangle | Mode::Freeform)
            && s.selection.region().is_some();
        if starts_over && s.is_snip() && has_work(s) && !s.armed {
            s.start_over = None;
            self.feedback(p, START_OVER_AGAIN_HINT, "right-click");
            return;
        }
        self.hide_hint();
        let Some(s) = &mut self.session else { return };
        let earlier =
            (s.press.is_none() && s.selection.region().is_some()).then(|| s.selection.clone());
        let outcome = s.selection.clear();
        if outcome == Outcome::None {
            return;
        }
        // Starting over starts the drawing over too. Right
        // after it, Ctrl+Z brings back the selection with its drawing and the drawing's
        // whole history; anything else done first lets them go. A right-click that cancels
        // a drag under way clears the drawing as one undo step instead.
        // TODO: observe whether Snipping Tool keeps the drawing.
        let cleared = match earlier {
            Some(selection) => {
                // Words found go with the selection, kept for Ctrl+Z.
                let words = if s.scan.words {
                    Some((self.text.take(), std::mem::take(&mut s.scan)))
                } else {
                    self.text.cancel();
                    s.scan = Scan::default();
                    None
                };
                let markup = s.markup.start_over();
                s.start_over = Some(StartedOver {
                    selection,
                    markup,
                    words,
                });
                Effect::Changed
            }
            None => s.markup.clear_drawing(),
        };
        if s.press.take().is_some() {
            s.nudged_until = None;
            s.magnetic.end_drag();
            s.markup.lost_release(p);
            log_drag(s.drag.take());
            flush_trace(&mut s.trace);
            self.reset_latches();
        }
        self.drawn(cleared, false);
        self.apply(outcome);
        self.show_deferred();
    }

    /// The middle button went down at `p`: it starts nothing on the overlay; with something
    /// drawn, outside the selection it shows the press was held back, as the main button's.
    fn on_middle_down(&mut self, p: Point) {
        if self.needs_bound_guard() {
            self.dispatch_published_foreground_reply();
            if self.session.is_none() || (self.needs_bound_guard() && !self.guard_game_input(false))
            {
                return;
            }
        }
        self.cancel_zone_shortcut();
        self.hide_tip();
        self.hide_hint();
        self.hide_key_tips();
        let Some(s) = &mut self.session else { return };
        if s.press.is_none() && holds_back(s, p) {
            s.start_over = None;
            self.held_back(p, "middle");
        }
    }

    /// Best known virtual-desktop pointer position when a press ends without `WM_LBUTTONUP`
    /// (`WM_CAPTURECHANGED` / `WM_CANCELMODE`).
    fn lost_release_point(&self) -> Point {
        (self.pointer_now)()
            .or_else(|| self.session.as_ref().and_then(|s| s.last_pointer))
            .unwrap_or(Point { x: 0, y: 0 })
    }

    /// Ends a press whose release never came, with the pointer at `p`: a drag of the selection
    /// ends there, as if released, and so does a stroke; a press on a control clicks nothing.
    fn on_lost_release(&mut self, p: Point) {
        self.pending_game_pointer = None;
        self.cursor_fresh.set(false);
        self.release_target(p);
        let Some(s) = &mut self.session else { return };
        s.ink = None;
        let press = s.press.take();
        if press.is_some() {
            flush_trace(&mut s.trace);
        }
        match press {
            Some(Press::Controls(_)) => {
                release_looks(&mut s.bar);
                self.redraw();
            }
            Some(Press::Chip(id)) => {
                chip_look(s, id, ControlState::Normal);
                self.redraw();
            }
            Some(Press::Markup) => {
                if let Some(bar) = s.markup.shown_toolbar_mut() {
                    release_looks(bar);
                }
                let effect = s.markup.lost_release(p);
                self.drawn(effect, true);
            }
            Some(Press::Selection) => {
                s.nudged_until = None;
                s.magnetic.end_drag();
                s.markup.lost_release(p);
                log_drag(s.drag.take());
                let outcome = release_selection(s, p);
                self.reset_latches();
                self.drag_ended();
                self.apply(outcome);
                self.show_deferred();
            }
            Some(Press::Swallowed) | None => {}
        }
        // SAFETY: plain call; releasing a capture we do not hold does nothing.
        unsafe {
            let _ = ReleaseCapture();
        }
    }

    /// The keys that can finish a snip with Ctrl.
    fn image_key(&self, vk: u16) -> bool {
        vk == u16::from(b'C') || vk == u16::from(b'S') || (vk == u16::from(b'T') && self.pins)
    }

    /// A key press with the modifiers `mods`; true when the overlay used it.
    fn on_key(&mut self, vk: u16, mods: Mods) -> bool {
        if !self.key_from_hook
            && self.needs_bound_guard()
            && !self.guard_game_input(vk == VK_ESCAPE.0)
        {
            return false;
        }
        // A disabled shortcut must leave the caption and its local history intact.
        if mods.ctrl && vk == u16::from(b'T') && !self.pins {
            return false;
        }
        if let Some(s) = &mut self.session
            && s.markup.caption_menu_key(vk)
        {
            if mods.ctrl {
                s.markup.dismiss_caption_menu();
                s.flyout_focus = None;
            } else {
                if vk == VK_ESCAPE.0 {
                    s.markup.dismiss_caption_menu();
                    s.flyout_focus = None;
                    self.redraw();
                } else {
                    self.toolbar_key(vk, mods);
                }
                return true;
            }
        }
        if let Some(s) = &mut self.session
            && (s.markup.editing_label() || s.markup.format_field())
        {
            // Let Windows compose Alt+numpad codes. The character arrives
            // as WM_CHAR on Alt release, after the last digit.
            if mods.alt && !mods.ctrl && (0x60..=0x69).contains(&vk) {
                return false;
            }
            // The context-menu key or Shift+F10.
            if !mods.ctrl
                && (vk == 0x5D || (vk == 0x79 && mods.shift))
                && s.markup.caption_menu_by_key(
                    snip_render::ViewTransform::IDENTITY,
                    &self.layout,
                    Some(s.bar.rect),
                )
            {
                self.focus_flyout(None);
                return true;
            }
            if let Some(effect) = s.markup.label_key(
                vk,
                mods.ctrl,
                mods.shift,
                mods.alt || (mods.ctrl && key_down(VK_MENU.0)),
            ) {
                self.drawn(effect, false);
                return true;
            }
            if !is_modifier(vk) {
                let effect = s.markup.finish_label(true);
                self.drawn(effect, false);
            }
        }
        let image_key = mods.ctrl && self.image_key(vk);
        // Shift can be the second modifier of Ctrl+Shift+C. Keep the
        // painted zone until a chord uses it or either modifier goes up.
        if !is_ctrl(vk)
            && !is_shift(vk)
            && (!image_key || (mods.shift && vk != u16::from(b'C')) || mods.alt)
        {
            self.cancel_zone_shortcut();
        }
        self.hide_tip();
        self.hide_hint();
        // A shortcut with Ctrl (not an arrow: those nudge with it) shows no lens for that
        // hold of Ctrl.
        if mods.ctrl && !is_modifier(vk) && !is_arrow(vk) {
            self.ctrl_chord();
        }
        let Some(s) = &mut self.session else {
            return false;
        };
        // Right after a start-over, Ctrl+Z brings back what it cleared; any other key (not
        // a modifier on its own) lets it go.
        if !is_modifier(vk) {
            // The user acts in the overlay: a focus loss from now on is theirs.
            s.handover = None;
            let start_over = s.start_over.take();
            if let Some(StartedOver {
                selection,
                markup,
                words,
            }) = start_over
                && mods.ctrl
                && vk == u16::from(b'Z')
                && s.press.is_none()
                && !s.is_picker()
            {
                s.selection.restore(selection);
                s.markup.restore(markup);
                match words {
                    // The words come back with Scan text mode as it was; their highlights
                    // repaint.
                    Some((state, mut scan)) => {
                        scan.shared.revision = scan.shared.revision.max(s.scan.shared.revision) + 1;
                        s.scan = scan;
                        self.text.restore(state);
                    }
                    // No words went with the start-over: Scan text starts again from a click.
                    None => s.markup.set_scan_text(false),
                }
                self.drawn(Effect::Changed, true);
                self.apply(Outcome::Redraw);
                return true;
            }
        }
        // Access keys come first: with the tips shown a letter is theirs, and Esc hides them.
        if self.access_key(vk, mods) {
            return true;
        }
        let Some(s) = &mut self.session else {
            return false;
        };
        let menu_open = s.bar.menu_open();
        let Mods { ctrl, shift, alt } = mods;
        if s.is_picker() {
            return self.picker_key(vk, mods);
        }
        // The Quick markup toolbar's focus and its flyout's, where they are.
        if self.toolbar_key(vk, mods) {
            return true;
        }
        // With a shape selected the arrows (not Alt+Down: the mode menu) are the shape's,
        // before keyboard selection, the pointer's nudge and the mode menu.
        if self.shape_arrow(vk, mods) {
            return true;
        }
        let Some(s) = &mut self.session else {
            return false;
        };
        let region = s.selection.region().cloned();
        // While the capture bar is away its buttons take no keys: no focus on one of them,
        // Tab and Alt+Down do not reach it.
        let away = bar_away(s);
        if away
            && s.focus
                .is_some_and(|f| s.bar.controls.iter().any(|c| c.id == f))
        {
            s.focus = None;
        }
        match vk {
            v if (v == VK_TAB.0 || (v == VK_DOWN.0 && alt)) && away => return false,
            v if v == VK_ESCAPE.0 => {
                if menu_open {
                    s.bar.key(s.focus, MenuKey::Escape);
                    self.refresh_zone();
                    self.redraw();
                } else if s.press == Some(Press::Markup) && s.markup.holds_tool() {
                    // A stroke or a shape under way goes; the overlay stays.
                    let effect = s.markup.cancel();
                    self.drawn(effect, true);
                } else if s.markup.close_flyout() {
                    self.redraw();
                } else if !self.end_keyboard_selection(false) {
                    if self
                        .session
                        .as_ref()
                        .is_some_and(Session::can_return_to_snip)
                    {
                        if !self.clear_active_extraction() {
                            self.close_extractor();
                        }
                    } else {
                        // Keyboard selection takes the first Esc; the next closes. On a standing
                        // selection, moved by the arrows or not, the first closes.
                        let hook = self.key_from_hook;
                        self.cancel_by(Cancel::Escape { hook });
                    }
                }
            }
            v if v == VK_RETURN.0 || v == VK_SPACE.0 => {
                let key = if v == VK_RETURN.0 {
                    MenuKey::Enter
                } else {
                    MenuKey::Space
                };
                if menu_open || s.focus.is_some_and(|f| s.bar.is_dropdown(f)) {
                    let response = s.bar.key(s.focus, key);
                    self.respond(response);
                } else if let Some(id) = s.focus {
                    self.activate(id);
                } else if key == MenuKey::Enter && s.selection.keyboard_rect().is_some() {
                    // Enter selects keyboard selection's rectangle, as a release would.
                    self.end_keyboard_selection(true);
                } else if key == MenuKey::Enter && region.is_none() {
                    // With nothing selected, Enter starts keyboard selection (Rectangle).
                    self.start_keyboard_selection();
                } else if key == MenuKey::Enter && region.is_some() && s.is_recording() {
                    self.start_recording();
                } else if let (MenuKey::Enter, Some(region), true) = (key, region, s.is_snip()) {
                    self.commit_selection(region, OverlayResult::Copy);
                } else if key == MenuKey::Space {
                    // Rectangle mode's zones go quiet for this capture, or come back.
                    self.toggle_zones_mute();
                }
            }
            v if v == VK_DOWN.0 && alt => {
                let response = s.bar.key(s.focus, MenuKey::AltDown);
                self.respond(response);
            }
            v if (v == VK_UP.0 || v == VK_DOWN.0) && menu_open => {
                let key = if v == VK_UP.0 {
                    MenuKey::Up
                } else {
                    MenuKey::Down
                };
                s.bar.key(s.focus, key);
                self.redraw();
            }
            v if v == VK_TAB.0 => {
                s.focus = Some(s.bar.next_focus(s.focus, shift));
                self.redraw();
            }
            // With words selected, Ctrl+C copies them and the overlay stays.
            v if ctrl
                && v == u16::from(b'C')
                && s.markup.scan_text_on()
                && s.scan.shared.selected.is_some() =>
            {
                self.copy_selected_text();
            }
            // The Text extractor never copies or saves the picture: Ctrl+C with
            // no word selected copies all the text, Ctrl+S and Ctrl+E do nothing.
            v if ctrl && v == u16::from(b'C') && s.is_extractor() => self.copy_all_text(),
            v if ctrl
                && (v == u16::from(b'S') || v == u16::from(b'E') || v == u16::from(b'T'))
                && s.is_extractor() => {}
            v if ctrl && v == u16::from(b'A') => {
                if !s.markup.scan_text_on() {
                    return false;
                }
                self.select_all_words();
            }
            // The Record side copies, saves and draws nothing.
            v if ctrl
                && s.is_recording()
                && (v == u16::from(b'C')
                    || v == u16::from(b'S')
                    || v == u16::from(b'T')
                    || v == u16::from(b'E')
                    || v == u16::from(b'Z')
                    || v == u16::from(b'Y')) => {}
            v if image_key => {
                let result = if v == u16::from(b'C') {
                    s.copy_action(shift && !alt)
                } else if v == u16::from(b'S') {
                    OverlayResult::SaveAs
                } else {
                    OverlayResult::Pin
                };
                if let Some(region) = region {
                    self.commit_selection(region, result);
                } else if s.zones.ctrl_at.take().is_some()
                    && s.press.is_none()
                    && s.focus.is_none()
                    && !menu_open
                    && s.is_snip()
                    && let Some(rect) = s.selection.zone()
                {
                    if let Some(token) = self.guard_commit_result() {
                        self.finish_result(result(Region::Rect(rect), None), token);
                    }
                } else {
                    #[cfg(feature = "test-hooks")]
                    if v == u16::from(b'C') {
                        s.copy_ignored = true;
                    }
                }
            }
            v if ctrl && v == u16::from(b'E') => self.toggle_quick_markup(),
            // Ctrl+U chooses Blur ("Blur (Ctrl + U)"), with the toolbar shown.
            v if ctrl && v == u16::from(b'U') => match s.markup.choose_blur(&self.layout) {
                Some(effect) => self.drawn(effect, true),
                None => return false,
            },
            // Ctrl+W chooses Select ("Select (Ctrl + W)"), with the toolbar shown.
            v if ctrl && v == u16::from(b'W') => match s.markup.choose_select(&self.layout) {
                Some(effect) => self.drawn(effect, true),
                None => return false,
            },
            // Undo cancels a stroke under way first: the rest of its drag
            // draws nothing.
            v if ctrl && v == u16::from(b'Z') => {
                let effect = s.markup.undo();
                self.drawn(effect, false);
            }
            v if ctrl && v == u16::from(b'Y') => {
                let effect = s.markup.redo();
                self.drawn(effect, false);
            }
            v if v == VK_DELETE.0 && !s.is_recording() => {
                if s.markup.delete_selected() {
                    self.drawn(Effect::Changed, true);
                }
            }
            // During keyboard selection, and on a standing rectangle, the arrows move and
            // resize it, Ctrl+arrows by ten.
            v if !alt && self.keyboard_selection_has_arrows() => {
                return self.keyboard_selection_arrow(v, ctrl, shift);
            }
            // On a standing freeform shape they do nothing: the pointer stays still too.
            v if !alt && is_arrow(v) && self.freeform_stands() => {}
            // Before the press and during a drag, the arrows nudge the pointer in Rectangle
            // and Freeform modes, with Ctrl held too ([`State::nudge`]).
            v if !alt => return self.nudge(v, shift),
            _ => return false,
        }
        true
    }

    /// A turn of the loop's wait for frames: `signalled` is the handle that woke it, `None`
    /// when it timed out.
    ///
    /// While a Window-mode hover late-latches ([`late_latch`], [`State::hover_latches`]), a
    /// window whose frame signal comes with a frame to paint does not paint it now: it waits
    /// for the latch timer, set for the compositor's next frame less the margin
    /// ([`latch_window`]); moves meanwhile only mark it stale. When the timer fires, the
    /// pointer is sampled and the frame painted.
    fn on_frame(&mut self, signalled: Option<HANDLE>) {
        // The lens's clock, waited on with the frame signals while something animates: its
        // moment, and nothing else of a frame's turn.
        if signalled.is_some() && signalled == self.lens_clock_wait() {
            self.on_lens_clock(Instant::now());
            return;
        }
        let timer_signalled = self
            .latch
            .timer
            .as_ref()
            .is_some_and(|t| signalled == Some(t.handle()));
        if let Some(timer) = &mut self.latch.timer
            && timer_signalled
        {
            timer.fired();
        }
        let latch_active = self.latch_active();
        let hover_latches = self.hover_latches();
        if timer_signalled {
            // Wakeup solely for a non-blocking late hover pointer check (no blocking Hover
            // or Cooldown latch is due yet): stay in the same compositor frame turn so a
            // crossing replaces the early commit in place via `marks_times`, and re-commit
            // only if the pointer actually crossed into a new hover target.
            let now = Instant::now();
            let blocking_due = self.windows.iter().any(|w| {
                w.latch.is_some_and(|l| {
                    l.due
                        || (l.at <= now + late_latch::DUE_SLACK
                            && (latch_active || l.kind == LatchKind::Cooldown))
                })
            });
            if !blocking_due {
                let mut check_due = false;
                for w in &mut self.windows {
                    if !hover_latches {
                        w.hover_check = None;
                    } else if w
                        .hover_check
                        .is_some_and(|at| at <= now + late_latch::DUE_SLACK)
                    {
                        w.hover_check = None;
                        check_due = true;
                    }
                }
                if check_due {
                    self.extractor_due(now);
                    self.watch_pointer();
                }
                self.arm_latch_timer();
                return;
            }
        }
        self.frame_turns = self.frame_turns.wrapping_add(1);
        // The Text extractor's next step, at the first frame it is due.
        self.extractor_due(Instant::now());
        let frame_driven = self.frame_driven();
        let latch_margin = self
            .latch
            .timer
            .is_some()
            .then(|| self.latch_margin())
            .flatten();
        let latching = latch_margin.is_some();
        let mut held_now = false;
        let mut cooldown_held = false;
        let monitor_hz = self.monitor_hz;
        #[cfg(test)]
        let compositor_clock = self.compositor_clock;
        #[cfg(not(test))]
        let compositor_clock = Layers::compositor_clock;
        let woke = self.turn.map(|t| t.woke);
        let woke_qpc = self.turn.and_then(|t| t.woke_qpc);
        let trace_on = frame_trace::on();
        let clock_signalled =
            signalled.is_some() && snip_render::window::transient::is_frame(signalled);
        for w in &mut self.windows {
            if clock_signalled {
                w.hover_check = None;
            }
            if clock_signalled
                || signalled.is_none()
                || (signalled.is_some() && w.pacer().frame_waitable() == signalled)
            {
                w.underlay_paced_at = None;
                w.idle_paced_at = None;
            }
            // The wait took this signal: the display can take a frame, whether or not this
            // window paints one now (the next input may paint it at once).
            if signalled.is_some() && w.pacer().frame_waitable() == signalled {
                w.signal_taken = true;
                let seen = Instant::now();
                w.took = Some((Taker::LoopWait, seen));
                w.signal_seen = Some(woke.unwrap_or(seen));
                if trace_on {
                    w.signal_qpc = Some(woke_qpc.unwrap_or_else(vblank_guard::qpc_now));
                    w.guard_look = None;
                }
                // Keep `w.immediate_cooldown_until` intact across clean signals so a move
                // arriving inside the same nominal refresh cannot bypass the cooldown via
                // `Go::Taken`; arm a cooldown latch timer ONLY when pending work (`w.stale`)
                // already exists.
                if let Some(until) =
                    paint::active_immediate_cooldown(w.immediate_cooldown_until, seen)
                {
                    if w.stale && w.latch.is_none() {
                        w.latch = Some(Latch {
                            at: until,
                            due: false,
                            kind: LatchKind::Cooldown,
                        });
                        cooldown_held = true;
                    }
                    continue;
                }
                w.immediate_cooldown_until = None;
                // Hover late-latching only applies to `marks` swap-chain frames (`w.marks_waiting`):
                // presenting to the swap chain early in the refresh spends its single frame credit,
                // whereas DComp-only zone flights (`!w.marks_waiting`, paced on `clock_signalled`)
                // only commit visual properties and can be overwritten immediately on a crossing
                // for the exact same compositor frame. Holding DComp-only commits behind the latch
                // timer buys zero latency and shrinks compositor headroom to ~1.5 ms, causing
                // intermittent missed refreshes in `zones hover fast` and `window sweep fast`.
                if let Some(margin) = latch_margin
                    && w.stale
                    && w.marks_waiting
                    && w.latch.is_none()
                {
                    let clock = compositor_clock(&w.stack);
                    w.latch = latch_window(w, clock, margin, monitor_hz);
                    held_now |= w.latch.is_some();
                }
            }
        }
        if held_now && let Some(s) = &mut self.session {
            s.hover_latched = s.hover_latched.saturating_add(1);
        }
        // Late-latched and cooldown-held frames whose time has come: the timer fired (or the
        // wait timed out).
        let now = Instant::now();
        let mut due = false;
        for w in &mut self.windows {
            if paint::active_immediate_cooldown(w.immediate_cooldown_until, now).is_none() {
                w.immediate_cooldown_until = None;
            }
            if !hover_latches
                || w.hover_check
                    .is_some_and(|at| at <= now + late_latch::DUE_SLACK)
            {
                w.hover_check = None;
            }
            if !latch_active && w.latch.is_some_and(|l| l.kind == LatchKind::Hover) {
                // The drag or hover sweep ended while a hover latch waited: show as other frames do.
                w.latch = None;
            } else if let Some(l) = &mut w.latch
                && !l.due
                && l.at <= now + late_latch::DUE_SLACK
            {
                l.due = true;
                due = true;
            }
        }
        let any_held = held_now || cooldown_held;
        // Window mode: a highlight change since the last frame shows now, if its window can
        // take a frame. Skip when we just armed a late-latch timer so the live pointer is
        // sampled when the timer fires 2 ms before the compositor's refresh.
        if !any_held {
            self.watch_pointer();
        }
        // The frame of a window that paints now shows the pointer where it is now; not
        // needed when the window signalled waits for its time.
        if due || (signalled.is_some() && !any_held) {
            self.catch_up_pointer();
        }
        // A drag's frame whose signal came just before the display's next refresh waits
        // until just past it, then shows the pointer where it is then ([`vblank_guard`]).
        if frame_driven && !latching && !any_held && self.wait_past_vblank(signalled) {
            self.catch_up_pointer();
        }
        if self.animating() {
            // When the wait timed out, only windows whose display can take a frame paint one
            // (or that showed none yet): presenting to one that cannot would block the
            // thread until it can.
            let painted = self.paint_windows(
                Taker::Frame,
                |w| w.stale,
                |t, shown, taken, _| {
                    if taken {
                        Go::Taken
                    } else if t.frame_ready() {
                        Go::Ready
                    } else if signalled.is_none() && !shown {
                        Go::First
                    } else {
                        Go::Wait
                    }
                },
            );
            if painted.is_err() {
                self.cancel_by(Cancel::Broken("a frame failed to paint"));
                self.end_exit(false);
            }
        }
        // A due frame with nothing to paint (the pointer back where it was) is done with.
        for w in &mut self.windows {
            if w.latch.is_some_and(|l| l.due) {
                w.latch = None;
            }
        }
        // After an early compositor-clock commit (or idle watch tick) while approaching an
        // edge, arm a non-blocking late pointer check at `HOVER_LATCH_MARGIN` before the
        // compositor's next frame. Uses `latch_at`, so VRR rate mismatches skip it.
        if clock_signalled
            && let Some(margin) = self
                .latch
                .timer
                .is_some()
                .then(|| self.latch_margin())
                .flatten()
        {
            let pointer_window = self
                .session
                .as_ref()
                .and_then(|s| s.last_pointer)
                .and_then(|p| {
                    self.windows
                        .iter()
                        .position(|w| w.image.is_some() && w.monitor.bounds.contains(p))
                });
            for (idx, w) in self.windows.iter_mut().enumerate() {
                if pointer_window.is_some_and(|i| i != idx) {
                    continue;
                }
                if w.image.is_some() && w.latch.is_none() && !w.marks_waiting {
                    let clock = compositor_clock(&w.stack);
                    w.hover_check = latch_at(w, clock, margin, monitor_hz);
                }
            }
        }
        self.arm_latch_timer();
    }

    /// During a drag, before the frame of the window whose frame signal the loop's wait
    /// just took (`signalled`): when that window will paint and the display's next refresh
    /// is less than [`vblank_guard::GUARD_US`] away, waits until just past it
    /// ([`vblank_guard`]). Whether it waited.
    fn wait_past_vblank(&mut self, signalled: Option<HANDLE>) -> bool {
        if signalled.is_none() {
            return false;
        }
        let game_ctx = self
            .session
            .as_ref()
            .map(|s| (s.activation, s.full_screen_game));
        let freq = vblank_guard::qpc_freq();
        let now = vblank_guard::qpc_now();
        let trace_on = frame_trace::on();
        let mut until = None;
        for w in &mut self.windows {
            if !w.stale || w.pacer().frame_waitable() != signalled {
                continue;
            }
            if let Some((activation, game)) = game_ctx
                && !paint::use_vblank_guard(
                    activation,
                    paint::window_on_game_output(w.monitor.bounds, game),
                )
            {
                if trace_on {
                    w.guard_look = Some(GuardLook {
                        at: now,
                        until: None,
                    });
                }
                continue;
            }
            until = w.vblank.wait_until(now, freq);
            if trace_on {
                w.guard_look = Some(GuardLook { at: now, until });
            }
            if until.is_some() {
                break;
            }
        }
        let Some(until) = until else {
            return false;
        };
        vblank_guard::spin_until(until);
        if let Some(drag) = self.session.as_mut().and_then(|s| s.drag.as_mut()) {
            drag.waited_for_vblank();
        }
        true
    }

    /// Arms the latch timer for the earliest late-latched, cooldown-held, or late hover
    /// pointer-check deadline, or disarms it when none waits.
    fn arm_latch_timer(&mut self) {
        let latch_active = self.latch_active();
        let hover_latches = self.hover_latches();
        let next = self
            .windows
            .iter()
            .flat_map(|w| {
                let latch = w
                    .latch
                    .filter(|l| {
                        !l.due && (latch_active || (l.kind == LatchKind::Cooldown && w.stale))
                    })
                    .map(|l| l.at);
                let check = hover_latches.then_some(w.hover_check).flatten();
                [latch, check].into_iter().flatten()
            })
            .min();
        if let Some(timer) = &mut self.latch.timer {
            match next {
                Some(at) => timer.arm(at),
                None => timer.disarm(),
            }
        }
    }

    /// A drag or hover sweep starts or ends: hover late latches clear while active cooldown
    /// deadlines remain enforced until they expire.
    pub(super) fn reset_latches(&mut self) {
        for w in &mut self.windows {
            if w.latch.is_some_and(|l| l.kind == LatchKind::Hover) {
                w.latch = None;
            }
            w.hover_check = None;
        }
        self.arm_latch_timer();
    }

    /// Session ended: drop every latch and cooldown deadline and disarm the latch timer.
    pub(super) fn clear_all_latches(&mut self) {
        for w in &mut self.windows {
            w.latch = None;
            w.hover_check = None;
            w.immediate_cooldown_until = None;
        }
        if let Some(timer) = &mut self.latch.timer {
            timer.disarm();
        }
    }

    fn respond(&mut self, response: BarResponse) {
        match response {
            BarResponse::Activated(id) => self.activate(id),
            BarResponse::Handled | BarResponse::Ignored => {
                self.refresh_zone();
                self.redraw();
            }
        }
    }

    fn activate(&mut self, id: ControlId) {
        self.activate_click(id, false);
    }

    fn activate_click(&mut self, id: ControlId, shift: bool) {
        let Some(s) = &mut self.session else { return };
        let region = s.selection.region().cloned();
        let picked = id.mode();
        // A frame from a different mode must never arm a Rectangle shortcut.
        if picked.is_some()
            || matches!(
                id,
                ControlId::Photo
                    | ControlId::Video
                    | ControlId::ToolColorPicker
                    | ControlId::ToolTextExtractor
                    | ControlId::Back
            )
        {
            s.highlight_shown = None;
            s.zones.ctrl_at = None;
        }
        if let Some(mode) = picked {
            if s.press == Some(Press::Markup) {
                s.ink = None;
            }
            let effect = s.markup.leave_drawing();
            self.drawn(effect, false);
            let Some(s) = &mut self.session else { return };
            // After a keyboard choice, Enter starts or confirms the selection.
            if s.is_snip() {
                s.focus = None;
            }
            s.markup.toolbar = None;
            s.markup.close_flyout();
            s.magnetic.end_drag();
            s.markup
                .set_record_action(s.mode.record_action(self.video_available, mode));
            // Moves over the menu bypass the selection. Full screen needs the monitor
            // under the pointer now, even if its last canvas position was elsewhere.
            if mode == Mode::FullScreen
                && (s.is_snip() || s.is_recording())
                && let Some(p) = s.last_pointer
            {
                s.selection.on_pointer(Pointer::Move(p));
            }
            let outcome = s.selection.set_mode(mode);
            if mode == Mode::Window {
                self.sync_window_list();
            }
            self.apply(outcome);
            if mode == Mode::Rectangle {
                self.prefetch_zones();
            }
            if matches!(mode, Mode::Rectangle | Mode::Window) {
                self.poll_cards();
            }
            return;
        }
        if self.activate_video(id) {
            return;
        }
        let Some(s) = &mut self.session else { return };
        match id {
            ControlId::QuickMarkup => self.toggle_quick_markup(),
            ControlId::ToolColorPicker => self.open_picker(),
            ControlId::ToolTextExtractor => self.open_extractor(),
            ControlId::Back => {
                if s.is_picker() {
                    self.close_picker();
                } else if s.can_return_to_snip() {
                    self.close_extractor();
                }
            }
            ControlId::FormatHex | ControlId::FormatRgb => {
                if let (Some(p), Some(format)) = (s.picker_mut(), ColorFormat::of(id)) {
                    p.format = format;
                    self.picker_format = format;
                    // The format chosen on the bar is the one `last` copies from now on.
                    self.picker_last_copied = format;
                }
                self.picker_bar();
                self.redraw();
            }
            ControlId::HexValue | ControlId::RgbValue => {
                if let Some(p) = s.picker()
                    && p.value().is_some()
                {
                    // Copied by hand: `last` copies in this format from now on.
                    self.picker_last_copied = p.format;
                    let colour = snip_render::ToastColour {
                        color: p.color,
                        format: p.format,
                    };
                    let at = s.bar.rect;
                    if let Some(token) = self.guard_commit_result() {
                        self.finish_result(OverlayResult::ColorCopied { colour, at }, token);
                    }
                }
            }
            ControlId::CopyOnClick => {
                self.picker_copy_on_click = !self.picker_copy_on_click;
                self.copy_on_click_changed = Some(self.picker_copy_on_click);
                self.picker_bar();
                self.redraw();
            }
            ControlId::Close => self.cancel_by(Cancel::CloseButton),
            ControlId::Discard => self.cancel_by(Cancel::DiscardButton),
            // A toggle: a second click ends Scan text mode.
            ControlId::ScanText if s.markup.scan_text_on() => self.leave_scan_text(),
            ControlId::ScanText => self.start_scan(),
            ControlId::CopyAllText => self.copy_all_text(),
            ControlId::CopySelectedText => self.copy_selected_text(),
            ControlId::QuickRedact => self.quick_redact(),
            ControlId::ExtractorAutoCopy | ControlId::ExtractorRemoveLineBreaks => {
                self.toggle_extractor(id);
            }
            ControlId::Copy => {
                if let Some(region) = region {
                    let action = s.copy_action(shift);
                    self.commit_selection(region, action);
                }
            }
            ControlId::Save => {
                if let Some(region) = region {
                    self.commit_selection(region, OverlayResult::SaveAs);
                }
            }
            ControlId::Pin => {
                if let Some(region) = region {
                    self.commit_selection(region, OverlayResult::Pin);
                }
            }
            // The drop-down opens on its own.
            _ => self.redraw(),
        }
    }

    fn toggle_quick_markup(&mut self) {
        if self.session.as_ref().is_none_or(|s| !s.is_snip()) {
            return;
        }
        self.cancel_scan();
        let Some(s) = &mut self.session else { return };
        let SessionMode::Snip { quick_markup, .. } = &mut s.mode else {
            return;
        };
        s.markup.set_scanning(false);
        s.markup.set_scan_text(false);
        *quick_markup = !*quick_markup;
        let on = *quick_markup;
        if let Some(c) = s
            .bar
            .controls
            .iter_mut()
            .find(|c| c.id == ControlId::QuickMarkup && c.state != ControlState::Disabled)
        {
            c.state = if on {
                ControlState::Checked
            } else {
                ControlState::Normal
            };
        }
        self.redraw();
    }

    fn apply(&mut self, outcome: Outcome) {
        // Any change of the selection (a move, a resize, a new one) drops its words and a
        // scan under way, and ends Scan text mode.
        if let Some(s) = &self.session
            && let Some(scanned) = &s.scan.region
            && s.selection.region() != Some(scanned)
        {
            self.cancel_scan();
            if let Some(s) = &mut self.session {
                s.markup.set_scan_text(false);
                // The Text extractor's glow and words go with them.
                s.extraction = s.extraction.cleared();
            }
        }
        let Some(s) = &mut self.session else { return };
        // A menu opened by keys before a drag sent the capture bar away closes with it, so
        // the next click is the screen's, not swallowed by a menu no one sees.
        if s.bar.menu_open() && bar_away(s) {
            s.bar.close_menu();
        }
        match outcome {
            Outcome::None => {}
            Outcome::Redraw => {
                // No region (a new selection drawn in place of it, or cleared): no toolbar.
                // The release places a new one for the new selection.
                if s.selection.region().is_none() {
                    s.markup.toolbar = None;
                    s.markup.close_flyout();
                }
                // A move or resize of the selection: the toolbar follows it.
                let bounds = s.selection.region().map(region_bounds);
                let dragging = s.press == Some(Press::Selection);
                let step = s
                    .markup
                    .toolbar
                    .as_ref()
                    .map(|strip| strip_step(strip, bounds, dragging));
                match step {
                    None | Some(StripStep::Keep) => {}
                    Some(StripStep::Hide) => {
                        if let Some(strip) = &mut s.markup.toolbar {
                            strip.hidden = true;
                        }
                        s.markup.close_flyout();
                    }
                    Some(StripStep::Show) => {
                        if let Some(strip) = &mut s.markup.toolbar {
                            strip.hidden = false;
                            strip.bar.hover(cursor_pos());
                        }
                    }
                    Some(StripStep::Place(bounds)) => {
                        s.markup.close_flyout();
                        s.markup
                            .set_picked_window(s.selection.picked_window().map(|w| w.bounds));
                        s.markup.place_toolbar(&self.layout, bounds);
                        s.markup.hover(cursor_pos());
                    }
                }
                self.redraw();
            }
            Outcome::Cancelled => self.cancel_by(Cancel::Selection),
            Outcome::Selected(region) => match s.mode {
                // The Text extractor reads the rectangle's text instead.
                SessionMode::Extractor { .. } => self.extract(),
                // The Record side: in combined capture mode (Win+Shift+R), selecting an area
                // starts recording immediately; in classic mode, show the Start bar.
                SessionMode::Record {
                    instant_record: true,
                    ..
                } => self.start_recording(),
                SessionMode::Record {
                    instant_record: false,
                    ..
                } => {
                    s.markup
                        .set_picked_window(s.selection.picked_window().map(|w| w.bounds));
                    s.markup.place_toolbar(&self.layout, region_bounds(&region));
                    self.redraw();
                }
                SessionMode::Picker { .. } => {}
                SessionMode::Snip { .. } => {
                    if !s.keeps_selection() {
                        if let Some(Ok(found)) =
                            s.hidden_scan.as_ref().map(mpsc::Receiver::try_recv)
                        {
                            s.hidden_scan = None;
                            s.hidden_scan_clear = found.is_none();
                        }
                        // This new selection goes straight out: nothing is drawn.
                        if let Some(token) = self.guard_commit_result() {
                            self.finish_result(OverlayResult::Copy(region, None), token);
                        }
                        return;
                    }
                    s.markup.set_record_action(
                        s.mode
                            .record_action(self.video_available, s.selection.mode()),
                    );
                    let bounds = region_bounds(&region);
                    s.markup
                        .set_picked_window(s.selection.picked_window().map(|w| w.bounds));
                    s.markup.place_toolbar(&self.layout, bounds);
                    self.redraw();
                }
            },
        }
    }
}

/// A mouse button pressed or let go on an overlay shown [`Activation::Unfocused`], whose
/// `SetCapture` may not take while another program is in front: one line per press and
/// release, with whether the window holds the mouse capture as the message comes.
fn log_unfocused_button(hwnd: HWND, msg: u32) {
    let (button, down) = match msg {
        WM_LBUTTONDOWN => ("left", true),
        WM_LBUTTONUP => ("left", false),
        WM_RBUTTONDOWN => ("right", true),
        WM_RBUTTONUP => ("right", false),
        _ => ("middle", true),
    };
    // SAFETY: plain call.
    let captured = unsafe { GetCapture() } == hwnd;
    info!(
        button,
        down, captured, "overlay: a mouse button without the focus"
    );
}

/// A standing selection keeps its visible edits even if Quick markup was turned off
/// for the next selection. Finish a tool's drag where it last went before copying.
fn capture_drawing(s: &mut Session) -> Option<Document> {
    if s.press == Some(Press::Markup) && s.markup.holds_tool() {
        s.ink = None;
        let _ = s.markup.finish_drag();
    }
    s.markup.take_drawing()
}

/// What the watch timer does with the open overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WatchStep {
    Stay,
    /// The overlay is not in front: its keys come from the keyboard hook from now on, as
    /// for an overlay opened without the focus.
    KeysFromHook,
    Close(CloseReason),
    /// The focus went to another program: the overlay cancels as Esc does.
    FocusLeft,
    /// The focus went elsewhere while the shell hands the foreground back after a shell
    /// surface's dismissal ([`shell::Handover`]): the overlay takes the foreground back, or,
    /// refused it, takes its keys from the hook over what is in front.
    Retake,
}

/// What the watch timer does, from the foreground window now (`foreground`, 0 for none;
/// `ours` when it is one of the overlay's windows, `app` when it is any of snip's). No
/// foreground window (a switch under way) or one of the overlay's changes nothing.
///
/// - Opened without the focus over `shown_over`: when another window is in front, the
///   overlay closes. The user switched away (Alt+Tab, the Win key, a click on the taskbar);
///   the overlay may now be hidden, and the hook would keep its keys from that window.
/// - During the shell's handover after a shell surface's dismissal (`handover`, see
///   [`shell::HANDOVER_GRACE`]), a focus loss that would close or cancel it takes the
///   foreground back instead ([`WatchStep::Retake`]).
/// - Focused, but never had the focus (`had_focus` false: Windows refused it, or the
///   program took it back), or lost it to a full-screen program (`full_screen`, only asked
///   then): its key messages go to that program, so the keys come from the hook instead.
///   Lost to another of snip's windows (a flyout, the toast, the corner card, an editor) it
///   stays; lost to any other program (Alt+Tab, the Win key, the taskbar) it cancels as Esc
///   does, as Snipping Tool's.
#[allow(clippy::too_many_arguments, reason = "everything the watch looks at")]
fn watch_step(
    activation: Activation,
    had_focus: bool,
    shown_over: isize,
    foreground: isize,
    ours: bool,
    app: bool,
    handover: bool,
    full_screen: impl FnOnce() -> Option<isize>,
) -> WatchStep {
    if foreground == 0 || ours {
        return WatchStep::Stay;
    }
    let step = match activation {
        Activation::Unfocused if foreground == shown_over => WatchStep::Stay,
        Activation::Unfocused => WatchStep::Close(CloseReason::ForegroundChanged),
        Activation::Focused if !had_focus => WatchStep::KeysFromHook,
        Activation::Focused if app => WatchStep::Stay,
        Activation::Focused if full_screen().is_some_and(|h| h == foreground) => {
            WatchStep::KeysFromHook
        }
        Activation::Focused => WatchStep::FocusLeft,
    };
    // Brought in front past a shell surface, the overlay loses the foreground as the shell
    // hands it back to the program that had it before: not the user switching away.
    match step {
        WatchStep::FocusLeft | WatchStep::Close(CloseReason::ForegroundChanged) if handover => {
            WatchStep::Retake
        }
        step => step,
    }
}

/// The pointer's shapes on the overlay: Windows' own, as Snipping Tool's overlay shows
/// (its cross, the arrow, resize and move pointers).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    Arrow,
    /// Windows' precision-select cross (`IDC_CROSS`), where a press starts a selection.
    Cross,
    /// Windows' text-select I-beam (`IDC_IBEAM`), over a recognised word or while dragging text.
    IBeam,
    SizeNs,
    SizeWe,
    SizeNesw,
    SizeNwse,
    SizeAll,
}

impl Shape {
    /// For the log.
    fn name(self) -> &'static str {
        match self {
            Shape::Arrow => "arrow",
            Shape::Cross => "cross",
            Shape::IBeam => "ibeam",
            Shape::SizeNs => "size-ns",
            Shape::SizeWe => "size-we",
            Shape::SizeNesw => "size-nesw",
            Shape::SizeNwse => "size-nwse",
            Shape::SizeAll => "size-all",
        }
    }
}

/// The shape for a pointer over the bar, the toolbar or the open menu (`on_controls`), or else
/// over the selected rectangle's `handle`, or where a press would start a selection
/// (`starts`, [`press_starts_selection`]): the arrow on the controls, a resize pointer on an
/// edge or corner, the move pointer inside the selection, the cross where a press starts a
/// selection, and the arrow anywhere else (outside a selection with a drawing on it: the
/// press there is held back).
fn pointer_shape(on_controls: bool, handle: Option<Handle>, starts: bool) -> Shape {
    if on_controls {
        return Shape::Arrow;
    }
    match handle {
        None if starts => Shape::Cross,
        None => Shape::Arrow,
        Some(Handle::N | Handle::S) => Shape::SizeNs,
        Some(Handle::E | Handle::W) => Shape::SizeWe,
        Some(Handle::NE | Handle::SW) => Shape::SizeNesw,
        Some(Handle::NW | Handle::SE) => Shape::SizeNwse,
        Some(Handle::Body) => Shape::SizeAll,
    }
}

/// Windows' cursor for `shape` (shared, never destroyed), or `None` if it cannot be loaded.
/// Cache once per shape so the first show loads just the shape it needs
/// and `WM_SETCURSOR` at 1-8 kHz never repeats `LoadCursorW`.
fn system_cursor(shape: Shape) -> Option<HCURSOR> {
    static CACHE: [OnceLock<isize>; 8] = [const { OnceLock::new() }; 8];
    let raw = cursor_handle(shape, &CACHE, |id| {
        // SAFETY: shared system cursors; plain calls; handles live for the process.
        unsafe { LoadCursorW(None, id) }.map_or(0, |h| h.0 as isize)
    });
    (raw != 0).then_some(HCURSOR(raw as *mut core::ffi::c_void))
}

fn cursor_handle(
    shape: Shape,
    cache: &[OnceLock<isize>; 8],
    load: impl FnOnce(PCWSTR) -> isize,
) -> isize {
    const IDS: [PCWSTR; 8] = [
        IDC_ARROW,
        IDC_CROSS,
        IDC_IBEAM,
        IDC_SIZENS,
        IDC_SIZEWE,
        IDC_SIZENESW,
        IDC_SIZENWSE,
        IDC_SIZEALL,
    ];
    let idx = match shape {
        Shape::Arrow => 0,
        Shape::Cross => 1,
        Shape::IBeam => 2,
        Shape::SizeNs => 3,
        Shape::SizeWe => 4,
        Shape::SizeNesw => 5,
        Shape::SizeNwse => 6,
        Shape::SizeAll => 7,
    };
    *cache[idx].get_or_init(|| load(IDS[idx]))
}

/// Calls Win32 `SetCursor` with a shared system cursor handle.
fn apply_system_cursor_win32(cursor: HCURSOR) {
    // SAFETY: a shared system cursor; plain call.
    unsafe {
        SetCursor(Some(cursor));
    }
}

/// The foreground window, 0 for none.
fn foreground_window() -> isize {
    // SAFETY: plain call.
    unsafe { GetForegroundWindow() }.0 as isize
}

/// Whether the window `hwnd` belongs to this process: one of snip's.
fn window_of_this_process(hwnd: isize) -> bool {
    let mut pid = 0;
    // SAFETY: plain calls; an invalid window handle leaves `pid` 0.
    unsafe {
        GetWindowThreadProcessId(HWND(hwnd as *mut _), Some(&mut pid));
        pid != 0 && pid == GetCurrentProcessId()
    }
}

/// The arrow keys.
fn is_arrow(vk: u16) -> bool {
    [VK_LEFT, VK_UP, VK_RIGHT, VK_DOWN]
        .iter()
        .any(|k| k.0 == vk)
}

/// Ctrl, either one or neither said.
fn is_ctrl(vk: u16) -> bool {
    [VK_CONTROL, VK_LCONTROL, VK_RCONTROL]
        .iter()
        .any(|k| k.0 == vk)
}

fn is_shift(vk: u16) -> bool {
    [VK_SHIFT, VK_LSHIFT, VK_RSHIFT].iter().any(|k| k.0 == vk)
}

/// Keys that only modify others: they leave a start-over to Ctrl+Z.
fn is_modifier(vk: u16) -> bool {
    [
        VK_CONTROL,
        VK_SHIFT,
        VK_MENU,
        VK_LCONTROL,
        VK_RCONTROL,
        VK_LSHIFT,
        VK_RSHIFT,
        VK_LMENU,
        VK_RMENU,
        VK_LWIN,
        VK_RWIN,
    ]
    .iter()
    .any(|k| k.0 == vk)
}

/// A drag rejected on release changes the preview even though it selects nothing.
fn release_selection(s: &mut Session, p: Point) -> Outcome {
    let before = s.selection.revision();
    match s.selection.on_pointer(Pointer::Up(p)) {
        Outcome::None if s.selection.revision() != before => Outcome::Redraw,
        outcome => outcome,
    }
}

/// Whether `p` is on the capture bar, its open menu, the toolbar, its flyout or a QR chip
/// (only the first two while the colour picker hides the rest).
fn over_controls(s: &Session, p: Point) -> bool {
    over_capture_bar(s, p)
        || (!s.is_picker() && (s.markup.over_controls(p) || chip_at(s, p).is_some()))
}

/// Shows `bar`'s button `id` pressed (a checked one keeps its look).
fn press_look(bar: &mut Bar, id: ControlId) {
    if let Some(c) = bar.controls.iter_mut().find(|c| c.id == id)
        && c.state != ControlState::Checked
    {
        c.state = ControlState::Pressed;
    }
}

/// The press on `bar` is over: no button looks pressed.
fn release_looks(bar: &mut Bar) {
    for c in &mut bar.controls {
        if c.state == ControlState::Pressed {
            c.state = ControlState::Normal;
        }
    }
}

#[cfg(test)]
mod tests;
