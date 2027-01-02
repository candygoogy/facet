//! Core: the always-running program behind `facet.exe`.
//!
//! Everything here runs on one thread, the UI thread, which owns the overlay, its renderer
//! and the frozen screen: freezing, reading the region back and painting happen here. Only
//! CPU work (encoding and saving) goes to a worker. The key hook, the hotkeys, the settings
//! watcher, the single-instance window, the clipboard's thread and the worker run on threads
//! of their own and reach this one through a channel and a wake-up message to Core's hidden
//! window.
//!
//! Flow of one capture: trigger, `desktop_is_interactive`, `freeze`, `window_snapshot`,
//! `Overlay::show`; then, when the overlay closes, `start_read` (the graphics card copies the
//! selection; later turns of the loop take it, never waiting, see [`Stage`]),
//! `copy_timed` (the clipboard's thread answers with `Event::Copied`), saving on the
//! worker, the sound, the "copied" toast and the corner preview.
//!
//! With a full-screen program in front (a game, a browser in F11) the overlay opens without
//! taking the focus, so the program is not minimised; its keys come from the keyboard hook,
//! which keeps them from the program while it is open. When that program also hides the
//! pointer (a game holding the mouse), nothing could be selected: its whole monitor is read
//! back right after the freeze instead, with no overlay.
//!
//! An open overlay never outlives what it was opened for: it closes as cancelled, as Esc
//! closes it, when the session locks or is disconnected, the PC goes to sleep or the display
//! changes (notices to Core's hidden window, [`windows_close_reason`]), and when its own
//! watch timer finds another window in front of it (`overlay_window::watch_step`).

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use snip_capture::{
    CaptureError, FreezeOptions, FreezeTiming, Frozen, Picture, Readback, SparePictures,
    WarmDuplication, WindowProgress, start_read,
};
use snip_draw::{Document, PictureChange};
use snip_geometry::{Bitmap, Layout, Mode, Point, Rect, Region};
use snip_ipc::{AudioChanges, AudioChoice};
use snip_output::save::Replacement;
use snip_output::{Kind, LocalTime, SaveOutcome, file_name};
use snip_render::window::transient::{HostSlot, primary_work_area};
use snip_render::window::{ShowSteps, StagedToast, Toast};
use snip_render::{
    Flattening, PreviewAction, PreviewNote, Renderer, ToastSays, ToolKeys, TrayItem, flatten,
    start_flatten_parts,
};
use snip_settings::{
    FirstRun, ImageFormat, ModeName, Notification, Reading as SettingsRead, RectangleZones,
    Screenshots, Settings, Shortcut, ToolName,
};
use snip_win::hang::{Watch, Work};
use snip_win::notification;
use snip_win::screenclip::{self, AlwaysStatus, ClipKind, ClipRequest};
use snip_win::{
    FullScreenCheck, HookEvent, HotKeys, Journal, KeyRouting, KeyboardHook, OverlayKey,
    PRINT_SCREEN, RegistryStore, STARTUP, SaveFailure, Store, SystemSetting, TestRegistryStore,
    Tray, TrayCommand, Trigger, Watchdog, WinError,
};
use tracing::{debug, error, info, info_span, warn};
use windows::Win32::Foundation::{
    HANDLE, HWND, LPARAM, LRESULT, WAIT_EVENT, WAIT_OBJECT_0, WAIT_TIMEOUT, WPARAM,
};
use windows::Win32::Graphics::Direct3D11::ID3D11Device;
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{
    ES_CONTINUOUS, ES_DISPLAY_REQUIRED, EXECUTION_STATE, HPOWERNOTIFY,
    RegisterPowerSettingNotification, SetThreadExecutionState, UnregisterPowerSettingNotification,
};
use windows::Win32::System::RemoteDesktop::WTSUnRegisterSessionNotification;
use windows::Win32::System::Shutdown::{ShutdownBlockReasonCreate, ShutdownBlockReasonDestroy};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::SystemServices::GUID_SESSION_DISPLAY_STATUS;
use windows::Win32::System::Threading::{
    GetCurrentThread, INFINITE, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DEVICE_NOTIFY_WINDOW_HANDLE, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetForegroundWindow, GetMessageW, KillTimer, MSG, MWMO_INPUTAVAILABLE,
    MsgWaitForMultipleObjectsEx, PBT_POWERSETTINGCHANGE, PM_REMOVE, PeekMessageW, PostMessageW,
    PostQuitMessage, QS_ALLINPUT, RegisterClassExW, SetTimer, SetWindowTextW, TranslateMessage,
    WM_APP, WM_CLIPBOARDUPDATE, WM_DISPLAYCHANGE, WM_ENDSESSION, WM_INPUT, WM_MOUSEMOVE,
    WM_POWERBROADCAST, WM_QUERYENDSESSION, WM_QUIT, WM_SETCURSOR, WM_SETTINGCHANGE, WM_TIMER,
    WM_WTSSESSION_CHANGE, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_OVERLAPPED, WTS_SESSION_UNLOCK,
};
use windows::core::{PCWSTR, w};

use crate::command::{Command, Switch, UiWindow, link_is_echo, mode_from_name, parse_command};
use crate::editor_window::{Editor, EditorOptions, EditorRequest, EditorSource, SaveInput};
use crate::frame_pacing::log_entrance_frames;
use crate::frame_trace;
use crate::idle_trim::{self, IdleTrim};
#[cfg(test)]
mod cases_tests;
mod explorer;
mod recovery;

mod ahead;
mod alt_prt_scn;
mod capture;
mod delivery;
mod drawings;
mod editors;
mod event_loop;
mod keys;
mod notices;
mod options;
mod pins;
mod previews;
mod recordings;
mod saving;
mod session;
mod settings;
mod start;
mod system;
mod tray;
use ahead::{DeviceRetry, PrefixCheck};
#[cfg(test)]
use alt_prt_scn::window_copy_says;
pub(crate) use capture::run_token;
use capture::{InstantKind, InstantRequest, Start, capture_choices, graphics_in_use, link_mode};
#[cfg(test)]
use capture::{
    freeze_window, instant_game_record_target, instant_region, overlay_activation,
    screenshot_pointer, zone_game_window,
};
#[cfg(test)]
use delivery::{
    CLOSED_COPIED, CLOSED_COPIED_SAVED, CLOSED_NOT_COPIED, CLOSED_SAVED, ClipFeed, Coming,
    sound_wanted, toast_wanted,
};
use delivery::{
    CaptureOutput, ClosedCapture, Delivery, DuePicture, FilePlan, Held, LastCapture, READ_LIMIT,
    Reading, Show, Stage, copy_failed_toast, drop_due_picture, file_plan, next_show,
};
pub(crate) use delivery::{CopyEnd, ms_since};
#[cfg(test)]
use drawings::flatten_frozen;
use drawings::{DrawingOutcome, frozen_images, masked, start_flatten_frozen};
use editors::UnsavedRound;
use keys::{Keys, RoutingState, changed_choices};
#[cfg(test)]
use keys::{RouteKeys, hook_event, hook_sink, key_bindings};
use notices::{TextNotice, Waiting, Warning};
#[cfg(test)]
use options::no_full_screen;
use options::{
    CaptureImage, CopyFileFn, CopyImageFn, CopyReply, DisplayHoldFn, FreezeFn, RevealFn,
    TrayFactory, UiLauncher, copy_capture,
};
pub use options::{CopyDone, DATA_DIR_VAR, Options, ran_before, system_store, test_registry};
use pins::{PIN_SAVE, PinWork};
#[cfg(test)]
use pins::{PinEditor, PinFlat, fit_bitmap_side, fit_bitmap_side_of};
#[cfg(test)]
pub(crate) use pins::{dispatch_editor_pin, framed_pin_pixels};
#[cfg(test)]
use previews::editor_from_card;
use previews::preview_wanted;
use recordings::{offer_video, recording_stop_reason};
use recovery::Offer;
pub(crate) use saving::{CountedWork, PngCopies, save_as_name};
use saving::{SaveJob, SavePicture, SaveTarget, SaveWorker, UnderWay, drag_png, pinned_save_job};
#[cfg(test)]
use saving::{log_save, place_png, png_copy_bytes, save};
use session::{
    ENDSESSION_CRITICAL, EndAnswer, EndBlock, SESSION_END_CLIPBOARD_WAIT, SESSION_END_LIMIT,
    flush_settings_for_session_end, windows_close_reason,
};
pub(crate) use session::{finish_open_with, finish_saves_for_session_end};
pub(crate) use settings::SETTINGS_GEN_RETRIES;
use settings::{
    AtStart, FrameMemory, SETTINGS_NOT_SAVED, SettingsFound, SettingsLook, SettingsReloader,
    Unreadable, settings_at_start,
};
#[cfg(test)]
use settings::{SETTINGS_STAY, SETTINGS_UNREADABLE};
use snip_win::LossAction;
use system::System;
pub use tray::TrayIcon;
use tray::menu_capture;

use crate::notify::{
    Click, ClipNotice, Kept, KeptCaptures, Notice, Notifier, NotifierFactory, no_notifier,
    parse_launch, windows_notifier,
};
use crate::overlay_window::{
    Activation, CaptureSource, CloseReason, ExtractorOptions, FrameTurn, Overlay, OverlayResult,
    paints_first,
};
use crate::pin::{PinEvent, PinId, PinManager, PinOptions, PinRequest};
use crate::prefix_warm::PrefixWarm;
use crate::preview_window::Preview;
use crate::record_flow::{
    ALREADY_RUNNING, Ending, RECORDING_OFF, RecordOptions, RecordRefusal, RecordSelection,
    Recorder, VideoEvent,
};
use crate::text_actions::TextSink;
use crate::tool_memory::ToolMemory;
use crate::tray_menu::TrayMenuWindow;
use crate::vblank_guard;
use crate::video_helper::VideoLauncher;
use crate::warm::{self, DropReason, Warm};
use crate::watch::{Seen, SettingsWatcher};
use crate::window_copy::WindowCopyWatch;
/// A toast whose leave the loop's timed wait reached later than this is logged: a stall, not
/// the wait's usual few milliseconds.
const TOAST_LATE: Duration = Duration::from_millis(250);

/// Core's hidden window: it wakes the UI thread and hears that the session ends.
const CLASS: PCWSTR = w!("snip-core");
/// Posted to the hidden window: events are waiting in the channel.
const WM_SNIP_WAKE: u32 = WM_APP + 0x51;
/// The hidden window's title once Core is ready; the end-to-end harness waits for it.
const READY_TITLE: PCWSTR = w!("snip ready");
/// Where the numbers of recordings' notices start: far above any capture's, so the two
/// never share a notification's tag or a picture's name.
const CLIP_IDS: u64 = 1 << 40;
/// The number of the notification that lets Windows list Facet in its notification
/// settings ([`App::send_first_notification`]): above every capture's and recording's.
const FIRST_NOTIFICATION_ID: u64 = u64::MAX;
/// What that notification says.
const FIRST_NOTIFICATION_TITLE: &str = "Facet can now be added to priority notifications";
/// See [`FIRST_NOTIFICATION_TITLE`].
const FIRST_NOTIFICATION_LINE: &str =
    "Choose it in Windows\u{2019} settings to see its notifications during Do Not Disturb.";
/// How often a settings file that cannot be read (locked, for example) is tried again.
const SETTINGS_RETRIES: u8 = 4;
/// The wait between two such tries.
const SETTINGS_RETRY_GAP: Duration = Duration::from_millis(250);
/// The hidden window's timer that drops the duplication sessions made ahead ([`warm::LIFE`]).
const WARM_TIMER: usize = 0x534E;
/// The hidden window's timer that writes the tool last chosen into the settings file
/// ([`TOOL_WRITE_DELAY`] after the last choice).
const TOOL_TIMER: usize = 0x534F;
/// How long after the last tool choice the settings file is written: a tool click never
/// waits on the disk, and several clicks in a row write once.
const TOOL_WRITE_DELAY: Duration = Duration::from_secs(2);
/// The hidden window's timer that makes the overlay's windows for the new monitors and
/// warms them ([`App::warm_overlay`]) once the display has stopped changing.
const LAYOUT_TIMER: usize = 0x5350;
/// How long after the last display change that happens: the changes come in bursts.
const LAYOUT_SETTLE: Duration = Duration::from_secs(1);
/// The hidden window's timer that asks for the session's notices again
/// ([`App::watch_the_session`]).
const SESSION_TIMER: usize = 0x5353;
/// Wake the deferred sign-out question even when a write never returns.
const SAVE_QUESTION_TIMER: usize = 0x5358;
/// The hidden window's timer that reads a settings file once more that could not be read
/// ([`App::settings_failed`]).
const SETTINGS_TIMER: usize = 0x5354;
/// How long after the last read that failed that happens: an editor may have been writing.
const SETTINGS_SECOND_LOOK: Duration = Duration::from_secs(1);
/// The hidden window's timer that gives the renderer's memory back ([`idle_trim::DELAY`]
/// after the last drawing).
const IDLE_TRIM_TIMER: usize = 0x5352;
/// A separate id so a queued tick cannot end a new ten-second idle period early.
const DRIVER_TRIM_TIMER: usize = 0x5357;
/// The hidden window's timer that sweeps the temporary folder while Core runs
/// ([`crate::record_flow::SWEEP_EVERY`]), so its copies go after about a day even when Core
/// runs for weeks without a recording. A window timer: it never wakes a sleeping PC.
const SWEEP_TIMER: usize = 0x5356;

/// Something another thread asks of the UI thread.
enum Event {
    /// A binding fired; with the moment the keyboard hook's callback saw its key, when it
    /// came through the hook ([`HookEvent::Trigger`]).
    Trigger(Trigger, Option<Instant>),
    /// A key Windows can also deliver via an ms-screenclip link.
    ScreenClip(Shortcut, Trigger, Instant),
    /// An instant copy with the clipboard ticket and time from key-down.
    InstantCapture(InstantRequest, Instant),
    /// A key for an overlay open without the focus, from the keyboard hook.
    OverlayKey(OverlayKey),
    /// The open overlay's activation changed (`Unfocused` <-> `Focused`, e.g. cursor-trap
    /// breakout or focus fallback): re-sync the keyboard hook's key routing immediately.
    OverlayActivationChanged,
    /// The screenshot key's modifiers started (`true`) or stopped being held alone, from
    /// the keyboard hook ([`HookEvent::Prefix`]).
    Prefix(bool),
    /// Alt+PrtScn went to Windows, which copies the active window; the keyboard hook saw it
    /// at the [`Instant`] ([`HookEvent::WindowCopy`]).
    WindowCopy(Instant),
    /// The clipboard changed (`WM_CLIPBOARDUPDATE`), heard only while the Alt+PrtScn toast
    /// can show (`App::sync_clipboard_listener`).
    ClipboardChanged,
    /// The session locked, the PC sleeps, the display changed...: an open overlay closes,
    /// and the duplication sessions made ahead go.
    CloseOverlay(CloseReason),
    /// The session locked or was disconnected, the PC is going to sleep or the display
    /// turned off (named for the log): a recording under way stops and keeps its file, a
    /// countdown is discarded.
    StopRecording(&'static str),
    /// The session display is on, including the first notice at registration.
    DisplayOn,
    /// The session unlocked.
    Unlocked,
    /// The session reconnected or the computer woke up.
    Back(CloseReason),
    Args(Vec<String>),
    /// A click or a menu choice of the tray icon.
    Tray(TrayCommand),
    /// A row picked in snip's tray menu, the menu already hidden.
    TrayMenu(TrayCommand),
    /// Settings read and parsed off the UI thread after flushing pending Core writes
    /// (`None` when an off-thread reload aborted or failed to read/parse).
    SettingsLoaded(SettingsLook),
    /// The same from the second look at a file that could not be read ([`SETTINGS_TIMER`]).
    SettingsRechecked(SettingsLook),
    SettingsRetry,
    /// With the delay's number: one cancelled as its time was up starts nothing.
    DelayOver(Option<ModeName>, u64),
    Saved {
        capture: u64,
        outcome: SaveOutcome,
        /// The window can be queried while the reply is queued or being handled.
        _reply: CountedWork,
    },
    /// End a pin's wait for the PNG shared by a capture's failed save.
    PinPngFailed(PinId),
    Preview {
        capture: u64,
        ticket: Option<u64>,
        action: PreviewAction,
    },
    /// A recording's corner card ended with `action`.
    ClipCard {
        id: u64,
        action: PreviewAction,
    },
    /// The clipboard's thread placed the picture of `capture` (or could not), at `at`.
    Copied {
        capture: u64,
        result: Result<(), snip_output::ClipError>,
        steps: snip_output::PlaceSteps,
        at: Instant,
    },
    /// A click on a Windows notification, with the arguments of the part clicked; from a
    /// COM thread.
    Notification(String),
    /// This notice did not go to Windows ([`crate::notify::RefusedSink`]).
    NotificationReturned(Notice),
    /// Windows asked to end the session while editors have unsaved edits: each is asked.
    AskUnsaved,
    /// A text recognition the overlay started has finished ([`Mailbox::text_sink`]).
    TextDone(snip_ocr::Done),
    /// A closure to run on the App, from [`AppHandle`].
    Call(Box<dyn FnOnce(&mut App) + Send>),
    /// The recording helper exited, or answered a request ([`Recorder`]).
    Video(VideoEvent),
}

/// Hands events to the UI thread from any thread.
#[derive(Clone)]
struct Mailbox {
    tx: Sender<Event>,
    /// Core's hidden window, as a number so it can cross threads.
    hwnd: isize,
    watch: Watch,
}

impl Mailbox {
    fn send(&self, event: Event) {
        let _ = self.deliver(event);
    }

    /// Wakes the UI thread with no event, from any thread: the loop then looks again at what
    /// it waits for (a read back's copy, [`App::run`]).
    fn waker(&self) -> snip_win::Wake {
        let hwnd = self.hwnd;
        Arc::new(move || {
            // SAFETY: posting to a window handle is safe even when the window is gone.
            let _ = unsafe {
                PostMessageW(
                    Some(HWND(hwnd as *mut _)),
                    WM_SNIP_WAKE,
                    WPARAM(0),
                    LPARAM(0),
                )
            };
        })
    }

    /// [`Mailbox::send`]; false when the App is gone and the event was dropped.
    fn deliver(&self, event: Event) -> bool {
        if self.tx.send(event).is_err() {
            return false;
        }
        self.watch.requested();
        // SAFETY: posting to a window handle is safe even when the window is gone.
        let _ = unsafe {
            PostMessageW(
                Some(HWND(self.hwnd as *mut _)),
                WM_SNIP_WAKE,
                WPARAM(0),
                LPARAM(0),
            )
        };
        true
    }

    /// Where the overlay's recognition results go: from the recognition thread to the UI
    /// thread as [`Event::TextDone`], as the worker's saves come back.
    fn text_sink(&self) -> TextSink {
        let mailbox = self.clone();
        TextSink::new(move |done| mailbox.send(Event::TextDone(done)))
    }
}

/// How long [`AppHandle::call`] waits for the UI thread to take a closure up: under the
/// 5 s that `facet.exe` waits for an answer, so it hears that Core is busy.
pub(crate) const CALL_WAIT: Duration = Duration::from_secs(4);
/// The states of a closure [`AppHandle::call`] hands over.
const CALL_WAITING: u8 = 0;
const CALL_RUNNING: u8 = 1;
const CALL_GIVEN_UP: u8 = 2;

/// Longest an off-thread settings reload waits for pending Core writes to flush to disk.
const SETTINGS_FLUSH_WAIT: Duration = Duration::from_secs(2);

/// Runs closures on Core's UI thread, where the [`App`] lives, from any other thread (the
/// pipe's connections). Cloneable; it does not keep the App alive.
#[derive(Clone)]
pub struct AppHandle {
    mailbox: Mailbox,
    reloader: SettingsReloader,
}

impl AppHandle {
    /// Flushes pending Core writes and reads + parses the settings file on the caller's
    /// thread (off Core's UI thread).
    pub(crate) fn reload_settings_off_thread(&self) -> Option<SettingsLook> {
        self.reloader.load(None)
    }
    /// Runs `f` on the App at the UI thread's next turn and returns its result; `None` once
    /// Core is shutting down (the App is gone, or goes before it runs `f`), or when the UI
    /// thread has not got to `f` within [`CALL_WAIT`] (a modal dialog runs its own loop, for
    /// example): `f` then never runs. Never call it on the UI thread itself.
    pub fn call<R: Send + 'static>(
        &self,
        f: impl FnOnce(&mut App) -> R + Send + 'static,
    ) -> Option<R> {
        self.call_within(f, CALL_WAIT)
    }

    /// [`AppHandle::call`], giving up after `wait`. Once `f` has started it is waited for,
    /// so a request either runs and is answered or does not run at all.
    pub fn call_within<R: Send + 'static>(
        &self,
        f: impl FnOnce(&mut App) -> R + Send + 'static,
        wait: Duration,
    ) -> Option<R> {
        let state = Arc::new(AtomicU8::new(CALL_WAITING));
        let job_state = Arc::clone(&state);
        let (tx, rx) = mpsc::sync_channel(1);
        let job = Box::new(move |app: &mut App| {
            let start = job_state.compare_exchange(
                CALL_WAITING,
                CALL_RUNNING,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
            if start.is_ok() {
                let _ = tx.send(f(app));
            }
        });
        if !self.mailbox.deliver(Event::Call(job)) {
            return None;
        }
        // An App dropped with the job still queued drops the job, and `tx` with it.
        match rx.recv_timeout(wait) {
            Ok(r) => Some(r),
            Err(RecvTimeoutError::Disconnected) => None,
            Err(RecvTimeoutError::Timeout) => {
                let gave_up = state.compare_exchange(
                    CALL_WAITING,
                    CALL_GIVEN_UP,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
                match gave_up {
                    Ok(_) => None,
                    // It started meanwhile: its result is moments away.
                    Err(_) => rx.recv().ok(),
                }
            }
        }
    }

    /// Runs `f` on the App at the UI thread's next turn, without waiting for it; false once
    /// the App is gone.
    pub(crate) fn post(&self, f: impl FnOnce(&mut App) + Send + 'static) -> bool {
        self.mailbox.deliver(Event::Call(Box::new(f)))
    }
}

thread_local! {
    /// The system changes of the App on this thread, for the hidden window's end of session.
    static SYSTEM: RefCell<Option<Rc<RefCell<System>>>> = const { RefCell::new(None) };
    /// The mailbox of the App on this thread, for the hidden window's session, power and
    /// display notices.
    static MAILBOX: RefCell<Option<Mailbox>> = const { RefCell::new(None) };
    /// The settings writer of the App on this thread, for the hidden window's end of session.
    static SETTINGS_FLUSH: RefCell<Option<snip_settings::Flusher>> = const { RefCell::new(None) };
    /// The saves under way of the App and the editors on this thread, for the hidden window's
    /// end of session.
    static SAVES: Arc<UnderWay> = Arc::default();
    /// Only the UI thread can settle these. WM_ENDSESSION must never wait for them.
    static SAVE_REPLIES: Arc<UnderWay> = Arc::default();
    /// Pictures still on their way to a window. An update waits for these too,
    /// but session end cannot wait for callbacks on its own thread.
    static PICTURES: Arc<UnderWay> = Arc::default();
    /// The Open with change under way. Quit and session end wait for it, each for a time.
    static OPEN_WITH: Arc<UnderWay> = Arc::default();
    /// Where the notifier's notices wait, for the hidden window's lock messages.
    static NOTICE_GATE: RefCell<Option<Arc<crate::notify::Gate>>> = const { RefCell::new(None) };
    /// Where the picture of the capture whose block is on the clipboard goes for its PNG
    /// ([`ClipFeed::handed`]), for the hidden window's end of session.
    static DUE_PICTURE: RefCell<std::rc::Weak<DuePicture>> = const { RefCell::new(std::rc::Weak::new()) };
    /// Unsaved pictures plus a blocker for capture work awaiting its outcome,
    /// for the hidden window's WM_QUERYENDSESSION.
    static UNSAVED_EDITORS: Cell<usize> = const { Cell::new(0) };
    /// Whether the hidden window holds the end of the session back.
    static END_BLOCK: Cell<EndBlock> = Cell::default();
}

fn post(events: impl IntoIterator<Item = Event>) {
    MAILBOX.with(|cell| {
        if let Ok(slot) = cell.try_borrow()
            && let Some(mailbox) = slot.as_ref()
        {
            events.into_iter().for_each(|event| mailbox.send(event));
        }
    });
}

/// Window procedures can run inside another message loop, without a borrow of App.
fn with_window_watch(f: impl FnOnce(&Watch)) {
    MAILBOX.with(|cell| {
        if let Ok(slot) = cell.try_borrow()
            && let Some(mailbox) = slot.as_ref()
        {
            f(&mailbox.watch);
        }
    });
}

/// A window noticed a device loss before the other windows could follow it.
pub(crate) fn rebuilding_device() {
    with_window_watch(|watch| watch.working(Work::DEVICE));
}

/// What [`App::apply`] did with new settings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Applied {
    /// The shortcuts another program holds, so they could not be registered; the others
    /// were. The settings window shows them (`Reply::Status`).
    pub failed_shortcuts: Vec<Shortcut>,
    /// A capture was under way: the settings wait for its end and are applied then.
    pub deferred: bool,
}

/// Core. Lives on the thread that made it, which runs its messages with [`App::run`] (or,
/// in tests, [`App::run_pending`]).
pub struct App {
    settings_path: PathBuf,
    /// Writes Core's remembered choices into the settings file off this thread
    /// ([`App::write_setting`]).
    settings_writer: snip_settings::Writer,
    /// Latest click per switch, initially the start of this Core session.
    microphone_at: i64,
    system_sound_at: i64,
    /// Incremented after each [`App::write_setting`] enqueue so off-thread reloads never
    /// overwrite a newer in-memory Core write with a stale snapshot from disk.
    settings_write_gen: Arc<AtomicU64>,
    /// The number of the next look at the settings file, for every reader of it.
    settings_looks: Arc<AtomicU64>,
    /// The newest look used ([`SettingsLook::order`]).
    settings_look: u64,
    /// True while a fallback off-thread reload (scheduled after dropping a stale snapshot) is
    /// already in flight, bounding fallback threads to at most one.
    settings_reload_pending: bool,
    settings: Settings,
    /// The mode and Quick markup state the overlay last closed with.
    remembered: Option<(Mode, bool)>,
    /// The tool last chosen, shared by the overlay and every editor.
    tools: ToolMemory,
    /// The tool [`TOOL_TIMER`] is set to write; `None` while no write waits.
    tool_due: Option<ToolName>,
    paused: bool,
    use_keys: bool,
    /// Tests that open an overlay on a real desktop ignore the session's own notices (a
    /// lock, the display going to sleep), which would close it halfway through.
    #[cfg(test)]
    ignore_system_closes: bool,
    /// First run is done: until it is, Core takes no key and changes no
    /// Windows setting. Decided at start from the file as it was; then it only turns on,
    /// when the first-run page's "Done" writes `first_run_done = true`.
    first_run_done: bool,
    /// Starts the windows helper's windows.
    ui: UiLauncher,
    freeze: FreezeFn,
    tray_factory: TrayFactory,
    /// The tray icon, while `general.tray_icon` is on and it could be made.
    tray: Option<Box<dyn TrayIcon>>,
    /// The tray icon's menu, while it is open or closing.
    tray_menu: Option<TrayMenuWindow>,
    /// The windows helper was warmed as the tray menu opened; told `cool` once it closes.
    ui_warmed: bool,
    /// A pin's right-click menu, while open: the pin, and the menu (the tray menu's window
    /// and design).
    pin_menu: Option<(PinId, TrayMenuWindow)>,
    /// The pin menu's window, kept hidden between uses.
    pin_menu_slot: HostSlot,
    /// Its window, hidden while it waits for the next opening.
    tray_menu_slot: HostSlot,
    system: Rc<RefCell<System>>,
    events: Receiver<Event>,
    mailbox: Mailbox,
    hwnd: HWND,
    /// The hidden window's registration for the session display's state (on, off, dimmed),
    /// unregistered before the window goes.
    display_notify: Option<HPOWERNOTIFY>,
    /// The lines of the toasts asked for, also when none could show (tests).
    #[cfg(test)]
    toasts_said: Vec<&'static str>,
    /// Windowless tests can accept a card and choose a file without opening either window.
    #[cfg(test)]
    test_cards: Option<Sender<(u64, PreviewNote)>>,
    #[cfg(test)]
    test_toast: Option<Sender<ToastSays>>,
    #[cfg(test)]
    test_save_elsewhere: Option<PathBuf>,
    keys: Keys,
    /// What the last [`App::apply`] did, with the failed keys kept up to date as keys are
    /// installed and dropped (pause).
    applied: Applied,
    /// Settings read while a capture was under way, applied when it ends.
    deferred: Option<Settings>,
    /// How many times a key was registered with Windows: each hotkey, and the keyboard hook
    /// once for all of its keys.
    key_registrations: u64,
    watcher: Option<SettingsWatcher>,
    overlay: Option<Overlay>,
    preview: Option<Preview>,
    /// The "copied" toast, until it has closed itself.
    toast: Option<Toast>,
    /// The toast's and the card's windows, hidden while they wait for their next use.
    toast_slot: HostSlot,
    card_slot: HostSlot,
    /// The toast and the card of the last capture, until they show.
    waiting: Waiting,
    /// After Alt+PrtScn: waiting for Windows' copy to reach the clipboard.
    window_copy: WindowCopyWatch,
    /// The active window Alt+PrtScn copies hides itself from screenshots: its toast says so
    /// ([`window_copy_says`]).
    window_copy_hidden: Option<snip_win::HiddenWindow>,
    /// The hidden window gets `WM_CLIPBOARDUPDATE` ([`App::sync_clipboard_listener`]).
    clipboard_listening: bool,
    /// Where the last confirmed capture is on its way to the clipboard.
    stage: Stage,
    /// Its picture, while the graphics card copies it back.
    reading: Option<Reading>,
    saver: Option<SaveWorker>,
    last: Option<LastCapture>,
    next_capture: u64,
    /// The next number of a recording's notice: a sequence of its own, so a clip never
    /// makes the last capture's notice older than the latest ([`CLIP_IDS`]).
    next_clip: u64,
    /// The newest one's that was told of.
    newest_clip: u64,
    captures_started: u64,
    last_ignored_trigger: Option<Instant>,
    /// The hook must leave Alt+PrtScn to Windows while this delay runs.
    delay_pending: Arc<AtomicBool>,
    /// Dropped, it ends the waiting delay's thread before its time ([`App::cancel_delay`]).
    delay_cancel: Option<Sender<()>>,
    /// The number of the delay started last.
    delay_id: u64,
    /// See [`Options::session_locked`].
    session_locked: fn() -> Option<bool>,
    /// See [`Options::session_notices`].
    session_notices: fn(HWND) -> Result<(), WinError>,
    /// The session's notices come: registered.
    session_notices_come: bool,
    /// How many times Windows refused them.
    session_refused: u32,
    /// Whether the session is locked: Facet then shows nothing until the unlock
    /// ([`App::set_locked`]). `None` while Windows does not say: only Facet's own windows
    /// show then, which the lock screen never does.
    locked: Option<bool>,
    held: Held,
    /// The settings file could not be read at the start, nor since: the defaults are in use
    /// with automatic saving off, and no Windows setting is touched.
    settings_unreadable: bool,
    pub(crate) open_with: crate::shell_setup::Live,
    /// It could be read, at the start or since.
    settings_read: bool,
    /// The `last_tool` it named when it was last read, and the one Core gave to be written
    /// since.
    tool_said: (Option<ToolName>, Option<ToolName>),
    frame_memory: FrameMemory,
    /// The last read of the settings file failed.
    settings_failing: bool,
    /// The user was told so, until a good read.
    unreadable_told: bool,
    /// Remember the text actually applied, including pipe reads and retries.
    settings_text: Arc<str>,
    /// The user was told that a choice could not be saved, until the text changes.
    not_saved_told: bool,
    /// Pause or Resume was chosen while it could not be read.
    pause_chosen: bool,
    /// The wrong values of the settings file the user was told of last.
    wrong_told: Vec<String>,
    /// The lines made for it so far: a toast's text is static, so each is made once.
    wrong_lines: Vec<&'static str>,
    /// The captures finished because their overlay was closed, not by the user, that have
    /// not said so yet ([`App::closed_done`]).
    closed: Vec<ClosedCapture>,
    /// For tests: a picture on its way back from the graphics card fails, as a lost device
    /// makes it.
    #[cfg(test)]
    fail_read: bool,
    settings_retries: u8,
    trigger_at: Option<Instant>,
    /// For a trigger from the keyboard hook: the milliseconds from the hook's callback to
    /// the UI thread taking it up (the hop between the two threads), logged with the
    /// capture.
    hook_ms: Option<f64>,
    /// One time for each of Win+Shift+S, R and T. Links can arrive out of order.
    last_hook_trigger: [Option<(Shortcut, Instant)>; 3],
    /// The keyboard hook's routing switches as Core last set them: the overlay's keys (an
    /// overlay open without the focus), and Esc only (a recording's countdown or pending game
    /// foreground acquisition).
    routing: RoutingState,
    /// Optional test stand-in for `keys.routing` so `sync_key_routing` can be exercised in
    /// unit tests without installing a global Windows keyboard hook.
    #[cfg(test)]
    routing_probe: Option<std::rc::Rc<tests::FakeRouting>>,
    /// Preparation while the shortcut's modifiers are held. Even without duplication
    /// (over a game), the raised windows and priorities need the same expiry.
    warm: Warm<Option<WarmDuplication>>,
    /// Only destinations, never duplication sessions. Released at the idle trim.
    spare_pictures: Option<SparePictures>,
    /// Fresh non-fullscreen check captured when `on_prefix(true)` warmed Desktop Duplication,
    /// reused inside `capture()` if `S` follows within 100 ms on the same foreground window.
    warm_fs_check: Option<PrefixCheck>,
    /// When the renderer gives back the memory it keeps between drawings.
    idle_trim: IdleTrim,
    /// When the Win+Shift prefix warms the overlay's first frame.
    prefix_warm: PrefixWarm,
    /// The open editor windows, each on its own picture ("Mark up").
    editors: Vec<Editor>,
    /// The pictures pinned to the screen.
    pins: PinManager,
    /// The pin the next [`App::deliver`] reads the picture back for (auto-save and the pin's
    /// PNG; no clipboard), set just before it.
    pin_delivery: Option<PinId>,
    /// The next [`App::deliver`] is an instant capture with no overlay (PrtScn or
    /// Alt+PrtScn): a toast and a card still showing stay for the new ones to take their
    /// places. Set just before it.
    instant_delivery: Option<InstantRequest>,
    /// A wake message ([`Mailbox::waker`]) was handled on this turn of [`App::run`]: what it
    /// woke the loop for may be done, so the loop looks again instead of waiting.
    woken: bool,
    /// Pictures pinned from an editor, on their way back from the graphics card for the
    /// pin's PNG ([`App::poll_pin_flattens`]).
    pin_flattens: Vec<PinWork>,
    /// Pin "Save as" keeps the existing PNG even if the pin closes before the reply.
    pin_saves: Vec<(u64, Kept)>,
    /// The count of the next pin's "Save as" job.
    next_pin_save: u64,
    /// Core asking the editors with unsaved edits, one after the other, before it quits or
    /// the session ends ([`App::advance_unsaved`]).
    unsaved_round: Option<UnsavedRound>,
    /// The renderer the overlay and the editors share (none without windows).
    renderer: Option<Rc<Renderer>>,
    /// A retry on hardware after the display returns while Core is on WARP.
    device_retry: DeviceRetry,
    /// Its [`Renderer::generation`] the windows last followed ([`App::follow_device`]).
    device_generation: u64,
    /// Shows the Windows notification after a capture; none in this run: the card only.
    notifier: Option<Box<dyn Notifier>>,
    /// The captures a click on their notification can still open.
    kept: KeptCaptures,
    /// This run's name in the notifications' click arguments ([`crate::notify::launch_args`]).
    session: String,
    /// The data folder: the recordings' thumbnails go in its `notifications` folder.
    data_dir: PathBuf,
    /// The screen recording: the helper, and where the recording is.
    recorder: Recorder,
    /// The clips a click on their notification can still open, newest last.
    clips: std::collections::VecDeque<(u64, PathBuf)>,
    /// The recording's corner card showing (or asked for, in a run without windows): its
    /// clip number and what it says.
    clip_card: Option<(u64, PreviewNote)>,
    /// How a recording's folder and Copy buttons reach Explorer and the clipboard.
    reveal: RevealFn,
    copy_file: CopyFileFn,
    display_hold: DisplayHoldFn,
    /// The display is held on ([`App::sync_display_hold`]).
    display_held: bool,
    /// Reads whether a full-screen app/game is in front ([`Options::full_screen_check`]).
    full_screen_check: fn() -> FullScreenCheck,
    /// Reads the active window's visible frame for Alt+PrtScn ([`crate::window_copy::active_window_frame`]).
    active_window_frame: fn(isize) -> Option<Rect>,
    copy_image: CopyImageFn,
    png_copies: Rc<PngCopies>,
    quit: bool,
    update_quit: bool,
}

impl App {
    fn set_timer(&self, id: usize, after: Duration) -> bool {
        let ms = u32::try_from(after.as_millis()).unwrap_or(u32::MAX);
        // SAFETY: our window on this thread. With no callback it receives WM_TIMER.
        unsafe { SetTimer(Some(self.hwnd), id, ms, None) != 0 }
    }

    fn kill_timer(&self, id: usize) {
        // SAFETY: our window on this thread. An absent timer is harmless.
        let _ = unsafe { KillTimer(Some(self.hwnd), id) };
    }

    /// The settings in use: the last good ones read.
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// What the last [`App::apply`] did. Its failed keys are the ones failing now: none while
    /// paused, when no key is registered.
    pub fn last_applied(&self) -> &Applied {
        &self.applied
    }

    /// How many times a key was registered with Windows since start (each hotkey, and the
    /// keyboard hook once for all its keys); for tests.
    pub fn key_registrations(&self) -> u64 {
        self.key_registrations
    }

    /// Whether Core has been told to end (`snip quit`, the tray's Quit); for tests.
    pub fn quit_requested(&self) -> bool {
        self.quit
    }

    /// Whether Core is paused: the keys are Windows' again.
    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// How many triggers were taken up (not ignored) since start; for tests.
    pub fn captures_started(&self) -> u64 {
        self.captures_started
    }

    /// The overlay, when Core has windows; for tests.
    pub fn overlay(&self) -> Option<&Overlay> {
        self.overlay.as_ref()
    }

    /// Acts on a command line forwarded by a later launch, or given to this one.
    pub fn on_command(&mut self, command: Command) {
        self.watch_work(Work::REQUEST);
        match command {
            // Started again while first run isn't done: the Welcome page comes back, so
            // Facet never waits silently for it.
            Command::Start => {
                if !self.first_run_done {
                    self.open_ui(UiWindow::FirstRun);
                }
            }
            Command::Capture { mode, delay } => {
                self.request_screenshot(mode.map(crate::command::name_from_mode), delay)
            }
            Command::Record { mode } => {
                if let Err(why) = self.record_request(mode) {
                    info!(why, "record: not opened");
                }
            }
            Command::Pause => self.set_paused(true),
            Command::Resume => self.set_paused(false),
            // Each modified editor asks first; Core quits once they are answered, and a
            // cancel keeps it running.
            Command::Quit => self.ask_unsaved_editors(true),
            Command::Link(request) => self.on_link(request, Instant::now()),
            Command::Screenclip(Switch::On) => self.set_always(true),
            Command::Screenclip(Switch::Off) => self.set_always(false),
            // The launch prints it itself; nothing for Core to do.
            Command::Screenclip(Switch::Status) => {}
            // A launch starts the helper itself; this is for one handed over to Core.
            Command::Window(window) => self.open_ui(window),
            Command::Open(path) => self.open_picture_command(path),
            Command::Shell(action) => {
                if let Err(why) = action.run(self, App::external_clip) {
                    self.problem_toast(why);
                }
            }
            // Its own launch does the work, after ending Core; one handed over is dropped.
            Command::UninstallCleanup => info!("uninstall-cleanup: not done by Core"),
        }
    }

    /// Tells the user that Core's pipe still cannot listen ([`crate::ipc_server::NO_PIPE`]).
    pub(crate) fn tell_no_pipe(&mut self) {
        self.problem_toast(crate::ipc_server::NO_PIPE);
    }

    /// Starts the windows helper's `window` ([`Options::ui`]); a failure is logged.
    fn open_ui(&self, window: UiWindow) {
        if let Err(e) = (self.ui)(window) {
            warn!(?window, "facet-ui: cannot start it: {e}");
        }
    }

    /// An `ms-screenclip:` link Windows opened in snip, at `now`: a key the
    /// keyboard hook could not see, over an administrator window. It starts what the key
    /// would have, under the same rules (nothing while paused). Ignore a Windows key link
    /// soon after the hook took that same combination.
    fn on_link(&mut self, request: ClipRequest, now: Instant) {
        if self.paused {
            return;
        }
        if self
            .last_hook_trigger
            .iter()
            .flatten()
            .any(|&(key, seen)| request.shortcut == Some(key) && link_is_echo(Some(seen), now))
        {
            info!(?request.kind, "link: the keyboard hook already took this press");
            return;
        }
        info!(?request.kind, "link: a key the keyboard hook could not see");
        if let Some(key) = request.shortcut
            && let Some(&(_, trigger)) = self.keys.hooked.iter().find(|(k, _)| *k == key)
        {
            // A Windows key can have been reassigned to a different tool.
            // Any program can also send this link. Never expose clipboard
            // contents or take an instant picture on its authority.
            match trigger {
                Trigger::Screenshot
                | Trigger::Record
                | Trigger::TextExtractor
                | Trigger::ColorPicker => self.on_trigger(trigger),
                Trigger::PinClipboard | Trigger::WindowNow | Trigger::FullScreenNow => {
                    info!("link: this shortcut needs a direct key press")
                }
            }
            return;
        }
        match request.kind {
            ClipKind::Screenshot if request.mode.is_none() && request.delay_seconds == 0 => {
                self.on_trigger(Trigger::Screenshot);
            }
            // A link that names a mode or a delay is no key: it waits for a selection.
            ClipKind::Screenshot => {
                let mode = link_mode(
                    request.mode,
                    self.remembered
                        .map(|(m, _)| crate::command::name_from_mode(m)),
                    self.settings.screenshots.mode,
                );
                let delay = (request.delay_seconds > 0).then_some(request.delay_seconds);
                self.request_screenshot(Some(mode), delay);
            }
            ClipKind::TextExtractor => self.on_trigger(Trigger::TextExtractor),
            // Win+Shift+R is not Facet's then, but the link is: it says why
            // nothing happens, as a Record request does.
            ClipKind::Recording if !self.settings.recording.enabled => {
                info!("link: recording is off");
                self.drop_warm(DropReason::Unused);
                let area = self.toast_area();
                self.show_toast(
                    area,
                    ToastSays::Say(snip_render::ToastKind::Note, RECORDING_OFF),
                );
            }
            ClipKind::Recording => self.on_trigger(Trigger::Record),
            ClipKind::Other => info!("link: asks for nothing Facet does"),
        }
    }

    /// After the switch changed: when only the user can finish it (choosing the program for
    /// `ms-screenclip:` links), the step is logged and Windows Settings opens at Default apps.
    /// Not in a run without windows (tests).
    fn show_user_step(&self, status: Option<AlwaysStatus>) {
        let Some(AlwaysStatus::NeedsUserStep(step)) = status else {
            return;
        };
        info!(
            step,
            "always use Facet for Win+Shift+S: a step for the user"
        );
        if self.overlay.is_none() {
            return;
        }
        if let Err(e) = snip_win::open_address(screenclip::DEFAULT_APPS_PAGE) {
            warn!("cannot open Default apps: {e}");
        }
    }

    fn handle_event(&mut self, event: Event) {
        match event {
            Event::Trigger(t, hooked) => self.on_trigger_from(t, hooked),
            Event::ScreenClip(key, t, seen) => {
                if let Some(slot) = self
                    .last_hook_trigger
                    .iter_mut()
                    .find(|slot| slot.is_none_or(|(last, _)| last == key))
                {
                    *slot = Some((key, seen));
                }
                self.on_trigger_from(t, Some(seen));
            }
            // Esc during the countdown throws the recording away (the hook routes the keys
            // while it runs).
            Event::OverlayKey(key)
                if self.recorder.counting_down()
                    && key.vk == windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE.0 =>
            {
                info!("record: Esc during the countdown");
                self.recorder.send(snip_ipc::VideoRequest::Discard);
            }
            Event::OverlayKey(key) => {
                if let Some(overlay) = self.overlay.as_mut() {
                    overlay.on_hook_key(key);
                }
            }
            Event::OverlayActivationChanged => self.sync_key_routing(),
            Event::Video(e) => self.on_video_event(e),
            Event::Prefix(held) => self.on_prefix(held),
            Event::WindowCopy(seen) => self.on_window_copy(seen),
            Event::InstantCapture(request, seen) => self.on_instant_capture(request, seen),
            Event::ClipboardChanged => self.on_clipboard_changed(),
            // Closed as Esc closes it; `drain` then takes the result, which turns the hook's
            // key routing off, and dropping the session puts the priorities back. Sessions
            // made ahead may be for monitors or a desktop that are gone.
            #[cfg(test)]
            Event::CloseOverlay(reason) if self.ignore_system_closes => {
                info!(?reason, "test: the session's notice is ignored");
            }
            Event::CloseOverlay(reason) => {
                if matches!(
                    reason,
                    CloseReason::DisplayOff
                        | CloseReason::Suspending
                        | CloseReason::SessionDisconnected
                ) {
                    self.waiting.recovery.pause(reason);
                    self.waiting.interrupt_warning();
                }
                if self.waiting.recovery.card_open() {
                    self.preview = Preview::rest(self.take_preview());
                }
                if reason == CloseReason::DisplayOff {
                    self.device_retry = DeviceRetry::DisplayOff;
                }
                if reason == CloseReason::SessionLocked {
                    self.set_locked(true);
                }
                // The user left: the capture would start at a moment nobody chose, over
                // whatever is there after the return. A monitor change alone is no leaving.
                if self.delay_pending()
                    && matches!(
                        reason,
                        CloseReason::SessionLocked
                            | CloseReason::SessionDisconnected
                            | CloseReason::Suspending
                            | CloseReason::DisplayOff
                    )
                {
                    info!(?reason, "delay: cancelled");
                    self.cancel_delay();
                }
                self.drop_warm(DropReason::Changed);
                if let Some(overlay) = self.overlay.as_mut() {
                    overlay.cancel(reason);
                }
                if reason == CloseReason::DisplayChanged {
                    self.schedule_layout_warm();
                }
            }
            Event::StopRecording(why) => self.stop_recording_for(why),
            Event::Back(reason) => {
                self.waiting.recovery.resume(reason);
                self.waiting.retry_delivery();
            }
            Event::DisplayOn => {
                self.waiting.recovery.resume(CloseReason::DisplayOff);
                self.waiting.retry_delivery();
                let software = self
                    .renderer
                    .as_ref()
                    .is_some_and(|r| r.backend() == snip_render::Backend::Software);
                if self.device_retry.display_on(software) {
                    self.schedule_device_retry();
                }
            }
            Event::Unlocked => {
                self.waiting
                    .recovery
                    .resume(CloseReason::SessionDisconnected);
                self.set_locked(false);
            }
            Event::Args(args) => match parse_command(&args) {
                Ok(c) if crate::command::window_may_carry(&c) => self.on_command(c),
                Ok(_) => warn!("command line: only taken over the pipe; dropped"),
                Err(_) => warn!("command line: invalid arguments; dropped"),
            },
            Event::Tray(command) => self.on_tray(command),
            Event::TrayMenu(command) => {
                let can_record =
                    self.settings.recording.enabled && !self.recording() && !self.busy();
                if menu_capture(command, can_record) {
                    self.clear_for_menu_capture();
                }
                self.on_tray(command);
            }
            Event::SettingsLoaded(look) => {
                self.settings_reload_pending = false;
                self.apply_reloaded_settings(look);
            }
            Event::SettingsRechecked(look) => {
                // Not when a good read came while this one was under way.
                if matches!(look.found, SettingsFound::Failed)
                    && self.settings_failing
                    && self.is_newest_look(look.order)
                {
                    self.tell_unreadable();
                }
                self.apply_reloaded_settings(look);
            }
            Event::SettingsRetry => self.reload_settings(),
            // Cancelled when its time was already up.
            Event::DelayOver(_, id) if !self.delay_pending() || id != self.delay_id => {}
            Event::DelayOver(mode, _) => {
                self.cancel_delay();
                self.trigger_at = Some(Instant::now());
                self.hook_ms = None;
                self.capture(Start::Overlay(mode));
            }
            Event::Saved {
                capture,
                outcome,
                _reply,
            } => self.on_saved(capture, outcome),
            Event::PinPngFailed(pin) => self.pin_png_failed(pin),
            Event::Preview {
                capture,
                ticket,
                action,
            } => {
                // A late close from a replaced card is never the user's dismissal.
                match (self.waiting.recovery.get(capture), ticket) {
                    (Some(f), Some(t)) if f.offer == Offer::Card(t) => {
                        self.on_preview(capture, action)
                    }
                    (Some(_), None) if action == PreviewAction::Open => self.open_kept(capture),
                    (None, None) => self.on_preview(capture, action),
                    _ => {}
                }
            }
            Event::ClipCard { id, action } => self.on_clip_card(id, action),
            Event::Notification(args) => self.on_notification(&args),
            Event::NotificationReturned(n) => self.on_notification_returned(n),
            Event::TextDone(done) => {
                if let Some(o) = self.overlay.as_mut() {
                    o.text_done(done);
                }
            }
            Event::AskUnsaved => self.ask_unsaved_editors(false),
            Event::Call(f) => {
                self.watch_work(Work::REQUEST);
                let _ipc_span = info_span!("ipc").entered();
                f(self);
            }
            Event::Copied {
                capture,
                result,
                at,
                steps,
            } => self.on_copied(capture, result, at, steps),
        }
    }

    /// A sender for later launches' command lines (`InstanceGuard::on_args`).
    pub fn command_sender(&self) -> impl Fn(Vec<String>) + Send + 'static {
        let mb = self.mailbox.clone();
        move |args| mb.send(Event::Args(args))
    }

    /// A handle that runs closures on this App from other threads (the pipe's server).
    pub fn handle(&self) -> AppHandle {
        AppHandle {
            mailbox: self.mailbox.clone(),
            reloader: self.settings_reloader(),
        }
    }

    /// Opens the Text extractor's overlay for snip-ui, as a command line's capture opens
    /// the screenshot overlay: also while paused. False, and nothing opens, with text
    /// recognition off (`[text] enabled`).
    pub(crate) fn open_text_extractor(&mut self) -> bool {
        if !self.settings.text.enabled {
            return false;
        }
        self.trigger_at = Some(Instant::now());
        self.hook_ms = None;
        self.capture(Start::TextExtractor);
        true
    }

    fn delay_pending(&self) -> bool {
        self.delay_pending.load(Ordering::Acquire)
    }

    /// A capture is under way: the overlay is open or a delayed capture waits. A command
    /// line's capture works while paused; a key's does not (see `on_trigger`).
    fn busy(&self) -> bool {
        self.delay_pending() || self.capture_open()
    }

    fn capture_open(&self) -> bool {
        self.overlay.as_ref().is_some_and(Overlay::is_open)
    }

    /// The overlay or a recording holds the keys and windows until capture ends.
    /// New settings wait until then ([`App::apply`]).
    fn capture_in_progress(&self) -> bool {
        self.capture_open() || self.recorder.active()
    }

    /// No delayed capture waits any more.
    fn cancel_delay(&mut self) {
        if self.delay_pending.swap(false, Ordering::AcqRel)
            && let Some(routing) = &self.keys.routing
        {
            routing.refresh_window_key();
        }
        self.delay_cancel = None;
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.shutdown();
        self.overlay = None;
        // SAFETY: our own window, on this thread; its pointer-free procedure needs no state.
        // Unregistering a window that never registered fails harmlessly.
        let _ = unsafe { WTSUnRegisterSessionNotification(self.hwnd) };
        if let Some(h) = self.display_notify.take() {
            // SAFETY: the handle `RegisterPowerSettingNotification` gave, unregistered once.
            let _ = unsafe { UnregisterPowerSettingNotification(h) };
        }
        // SAFETY: as above.
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}

fn extension(format: ImageFormat) -> &'static str {
    match format {
        ImageFormat::Png => "png",
        ImageFormat::Jpg => "jpg",
    }
}

pub(crate) fn local_now() -> LocalTime {
    // SAFETY: plain call.
    let t = unsafe { GetLocalTime() };
    let byte = |v: u16| u8::try_from(v).unwrap_or(0);
    LocalTime {
        year: t.wYear,
        month: byte(t.wMonth),
        day: byte(t.wDay),
        hour: byte(t.wHour),
        minute: byte(t.wMinute),
        second: byte(t.wSecond),
    }
}

/// Opens Explorer on the folder of `file`, with `file` selected. `file` is a clip Core made
/// in the recordings folder ([`snip_ipc::clip_path_allowed`]): no quote can be in it.
fn select_in_explorer(file: &Path) {
    use std::os::windows::process::CommandExt;
    let mut command = std::process::Command::new("explorer.exe");
    command.raw_arg(format!("/select,\"{}\"", file.display()));
    if let Err(e) = spawn_off_thread(command, None, |e| warn!("notification: {e}")) {
        warn!("notification: {e}");
    }
}

/// Check the folder on Explorer's worker too. A missing folder would silently
/// open a different one, and a disconnected share can take seconds to answer.
fn open_folder(
    folder: PathBuf,
    failed: impl FnOnce(String) + Send + 'static,
) -> Result<(), String> {
    let mut command = std::process::Command::new("explorer.exe");
    command.arg(&folder);
    spawn_off_thread(command, Some(folder), failed)
}

/// Starts `command` (Explorer, 5 to 30 ms to create the process) on a thread of its own, as
/// [`crate::ui_helper::start_ui_queued`] hands words to the helper, so the click's animation never waits for
/// it; `failed` hears why it did not start, on that thread.
fn spawn_off_thread(
    mut command: std::process::Command,
    folder: Option<PathBuf>,
    failed: impl FnOnce(String) + Send + 'static,
) -> Result<(), String> {
    std::thread::Builder::new()
        .name("explorer-start".into())
        .spawn(move || {
            if folder.is_some_and(|f| !f.is_dir()) {
                failed("the folder is unavailable".into());
            } else if let Err(e) = command.spawn() {
                failed(format!("cannot start Explorer ({e})"));
            }
        })
        .map(|_| ())
        .map_err(|e| format!("cannot start Explorer: no thread ({e})"))
}

fn create_core_window() -> Result<HWND, WinError> {
    let fail =
        |context: &'static str| move |e: windows::core::Error| WinError::new(context, e.code().0);
    // SAFETY: no module name: this program, which is never unloaded.
    let instance = unsafe { GetModuleHandleW(None) }.map_err(fail("GetModuleHandleW"))?;
    let class = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(core_proc),
        hInstance: instance.into(),
        lpszClassName: CLASS,
        ..Default::default()
    };
    // SAFETY: `class` is complete and its strings are static. A second registration (a
    // second App in one process, in tests) fails harmlessly.
    unsafe { RegisterClassExW(&class) };
    // SAFETY: the class is registered; the strings are static. A top-level window, never
    // shown: message-only windows do not hear that the session ends.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            CLASS,
            w!("snip"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance.into()),
            None,
        )
    }
    .map_err(fail("CreateWindowExW"))?;
    Ok(hwnd)
}

/// Holds the display on, or lets it go, for this thread (Core's UI thread, which outlives
/// every recording): `SetThreadExecutionState` with `ES_CONTINUOUS`, so the state stays
/// until the next call clears it. It does not stop the user turning the display off.
fn keep_display_on(on: bool) {
    let flags = if on {
        ES_CONTINUOUS.0 | ES_DISPLAY_REQUIRED.0
    } else {
        ES_CONTINUOUS.0
    };
    // SAFETY: plain flags, for this thread's own state.
    if unsafe { SetThreadExecutionState(EXECUTION_STATE(flags)) }.0 == 0 {
        warn!(on, "display: SetThreadExecutionState failed");
    }
}

unsafe extern "system" fn core_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        // Handled by the loop; inside a modal loop the events wait in the channel.
        WM_SNIP_WAKE => LRESULT(0),
        // Only while the Alt+PrtScn toast can show (`App::sync_clipboard_listener`).
        WM_CLIPBOARDUPDATE => {
            post([Event::ClipboardChanged]);
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            snip_win::invalidate_monitors_if_changed(msg, wp.0);
            // SAFETY: the default handling with the message's own arguments.
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        WM_WTSSESSION_CHANGE | WM_POWERBROADCAST | WM_DISPLAYCHANGE => {
            use windows::Win32::UI::WindowsAndMessaging::{
                PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND, WTS_CONSOLE_CONNECT,
                WTS_REMOTE_CONNECT,
            };
            let back = match (msg, wp.0 as u32) {
                (WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND) => {
                    info!("system resumed from sleep");
                    Some(Event::Back(CloseReason::Suspending))
                }
                (WM_WTSSESSION_CHANGE, WTS_CONSOLE_CONNECT | WTS_REMOTE_CONNECT) => {
                    Some(Event::Back(CloseReason::SessionDisconnected))
                }
                _ => None,
            };
            // Often sent rather than posted, so the loop does not see them: the event goes
            // through the channel, whose wake-up message is posted.
            if msg == WM_DISPLAYCHANGE {
                // The capture items and monitor layout cached per monitor may have changed.
                snip_capture::forget_monitors();
                snip_win::invalidate_monitors_cache();
            }
            let display = if msg == WM_POWERBROADCAST && wp.0 == PBT_POWERSETTINGCHANGE as usize {
                snip_win::session_display_state(lp)
            } else {
                None
            };
            // PowerMonitorOn, from GUID_SESSION_DISPLAY_STATUS only.
            let on = (display == Some(1)).then_some(Event::DisplayOn);
            let close = windows_close_reason(msg, wp.0, display).map(Event::CloseOverlay);
            let stop = recording_stop_reason(msg, wp.0, display).map(Event::StopRecording);
            let unlocked = (msg == WM_WTSSESSION_CHANGE && wp.0 == WTS_SESSION_UNLOCK as usize)
                .then_some(Event::Unlocked);
            let locked = matches!(close, Some(Event::CloseOverlay(CloseReason::SessionLocked)));
            if locked || unlocked.is_some() {
                // Ahead of the mailbox, which other work may hold up.
                NOTICE_GATE.with(|cell| {
                    if let Ok(slot) = cell.try_borrow()
                        && let Some(gate) = slot.as_ref()
                    {
                        gate.heard(locked);
                    }
                });
            }
            if close.is_some()
                || stop.is_some()
                || unlocked.is_some()
                || on.is_some()
                || back.is_some()
            {
                post(
                    close
                        .into_iter()
                        .chain(stop)
                        .chain(unlocked)
                        .chain(on)
                        .chain(back),
                );
            }
            // SAFETY: the default handling with the message's own arguments (TRUE for
            // WM_POWERBROADCAST).
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        // Ask about unsaved pictures only after returning FALSE to Windows.
        // The reason goes once all are resolved (`App::serve_editors`).
        WM_QUERYENDSESSION => {
            let unsaved = UNSAVED_EDITORS.get();
            let mut block = END_BLOCK.get();
            let answer = block.query(unsaved, lp.0);
            END_BLOCK.set(block);
            match answer {
                EndAnswer::Allow => {
                    if unsaved > 0 && lp.0 & ENDSESSION_CRITICAL != 0 {
                        warn!(unsaved, "session end: forced, unsaved edits are lost");
                    }
                    LRESULT(1)
                }
                EndAnswer::Block { set_reason } => {
                    if set_reason {
                        // SAFETY: our own top-level window; the string is static.
                        let made =
                            unsafe { ShutdownBlockReasonCreate(hwnd, w!("Unsaved screenshots")) };
                        if let Err(e) = made {
                            warn!("session end: cannot set the block's reason: {e}");
                        }
                    }
                    info!(unsaved, "session end: held back for unsaved screenshots");
                    post([Event::AskUnsaved]);
                    LRESULT(0)
                }
            }
        }
        WM_ENDSESSION => {
            EndBlock::cancel_retry();
            if wp.0 != 0 {
                with_window_watch(Watch::stop);
                let started = Instant::now();
                // The session ends and the process may be ended without notice after this
                // returns: render the clipboard now, without the picture of a capture still
                // being read back (this thread, which would send it, waits for the render).
                drop_due_picture();
                SYSTEM.with(|cell| {
                    if let Ok(slot) = cell.try_borrow()
                        && let Some(system) = slot.as_ref()
                        && let Ok(mut system) = system.try_borrow_mut()
                    {
                        system.exit(Some(SESSION_END_CLIPBOARD_WAIT));
                    }
                });
                flush_settings_for_session_end();
                finish_saves_for_session_end(SESSION_END_LIMIT.saturating_sub(started.elapsed()));
                finish_open_with(SESSION_END_LIMIT.saturating_sub(started.elapsed()));
            }
            LRESULT(0)
        }
        // SAFETY: the default handling with the message's own arguments.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

#[cfg(test)]
mod tests;
