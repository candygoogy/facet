//! The clip window the editor's frame, Windows' own title
//! bar and caption buttons with Mica behind the whole window, and Facet's content on a paced
//! swap chain: the video (its aspect kept, centred on a black plate with 8-DIP corners), the
//! timeline under it, then the clip bar (Play, the time, Volume; Trim and Create GIF with
//! their labels; Copy, Save as and the folder as icons with tooltips).
//!
//! The player ([`Player`]) runs Media Foundation on its own thread and gives each new
//! frame as a texture on the window's own device; the window shows it with
//! `Renderer::texture_image` (one image kept per texture slot) and repaints only what
//! changed: the plate for a new frame, the timeline when the playhead moves a pixel, the bar
//! when its time reads differently. Paused and still, it paints nothing and asks for no frame.
//!
//! Opening never waits on the window's thread: a worker remuxes a fragmented clip (a crash's
//! leftover, which does not seek exactly; the bar reads "Preparing…" meanwhile) and opens
//! the player; the window shows once the first frame is there, sized to the video. Copy,
//! Save as and the folder run on workers too and report back for the window's toast. Delete
//! lets the player go, moves the file to the Recycle Bin on a worker and closes the window;
//! should the move fail, the window stays, says so and plays the clip again.
//!
//! Trim mode and the GIF panel start from [`State::trim_requested`]
//! and [`State::gif_requested`].

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use snip_geometry::{Bitmap, Point, PointF, Rect, RectF, Size, dip_to_px};
use snip_media::{
    MediaError, Player, TICKS_PER_SECOND, TOO_SHORT, TrimRange, clip_is_fragmented, media_device,
    remux_unless, strip_thumbnails, time_of, trim_cancellable, trimmed_name,
};
use snip_output::{ClipError, ClipTicket, unique_path};
use snip_render::window::transient::work_area_for;
use snip_render::window::{
    frame_client_size, frame_outer_for, frame_scale, mica_or_solid, register_frame_class,
};
use snip_render::{
    Appear, Appearing, BLEND, Backdrop, Bar, BarAnimations, BarToast, CLIP_ROW_DIP, ClipBarState,
    ClipLook, ControlId, ControlState, DIALOG, FLYOUT, HintOpacity, ICON_FONT, Image, Looks,
    Motion, Painter, Presence, Renderer, TIP, Target, TextAlign, TextStyle, TimelineBar,
    TimelineView, ToastAnchor, ToastKind, ToastMessage, ToastSide, ToastText, Tooltip, UNFOLD,
    VolumeFlyout, bar_toast, bar_toast_rect, bar_toast_replaced, button_pace, clip_bar,
    format_elapsed, format_exact, measure_toast_text, paint_bar_toast, paint_bar_toast_replacing,
    replace_progress, timeline_bar, toast_gone, toast_leaves, toast_moving, tooltip_above,
    tooltip_for, volume_flyout,
};
use snip_win::message_data::{client_point, cursor_pos, track_leave};
use snip_win::{RecycleError, WinError};
use tracing::{info, warn};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Graphics::Gdi::{ClientToScreen, ValidateRect};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, VK_CONTROL, VK_DELETE, VK_ESCAPE, VK_LEFT, VK_RETURN,
    VK_RIGHT, VK_SHIFT, VK_SPACE, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW, MINMAXINFO,
    SW_HIDE, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos,
    SetWindowTextW, ShowWindow, WM_CAPTURECHANGED, WM_CLOSE, WM_DPICHANGED, WM_ERASEBKGND,
    WM_GETMINMAXINFO, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT,
    WM_SETTINGCHANGE, WM_SIZE, WM_SYSCOLORCHANGE, WM_THEMECHANGED, WS_EX_APPWINDOW,
    WS_EX_NOREDIRECTIONBITMAP, WS_OVERLAPPEDWINDOW,
};
use windows::core::{HSTRING, Interface, PCWSTR, w};

use crate::layer::{Layer, fade_due, frame_decision};

mod delete_ask;
mod gif;
mod temp_work;
mod trimming;

mod files;
mod input;
mod layout;
mod loop_frames;
mod opening;
mod painting;
mod player;
use files::{DeleteEnd, drop_elsewhere, separate_destination};
#[cfg(test)]
use files::{copy_clip, copy_to_clipboard, delete_clip, delete_for_good};
pub use input::ClipAction;
use input::file_actions;
#[cfg(test)]
use input::{action_of, clip_key, next_clip_focus, offered};
pub(crate) use layout::client_for;
use layout::fit_video;
pub use layout::{ClipLayout, clip_layout, clip_layout_for};
use loop_frames::ShownToast;
pub use opening::load_clip;
use opening::{
    ExternalSource, OpenTrace, Resume, centred_client, cursor_work_area, load_external, load_held,
    opens_playing, play_file, stand_in_shows,
};
#[cfg(test)]
use opening::{MAX_VALIDATING, Validation};
use painting::initial_looks;
#[cfg(test)]
use painting::merge;
use player::timeline_tooltip;
#[cfg(test)]
use player::{paused_playhead, step_target, timeline_time};

pub use gif::{Clipboard, GifSeams, SaveDialog};
use temp_work::{SaveGuard, TempWorker, copy_through_temp, say_not_saved};
pub(crate) use temp_work::{
    cut_temp_work, notices_open, saves_holding, sweep_leftovers, temp_work_cut, temp_work_running,
};
pub use trimming::trimmed_path;
#[cfg(test)]
use trimming::{
    HandleDrag, PendingTrim, apply_now, drag_trim, kept_of, min_kept_frames, place_trimmed,
    report_trim, strip_frames,
};
use trimming::{
    TrimEdit, TrimEnd, TrimJob, exact_ms, focus_lead_for, is_handle, seek_frame_at,
    too_short_to_trim, trim_key, trim_progress, trim_readouts,
};

/// The clip opens paused on its first frame, at full volume.
pub(crate) const START_VOLUME: f32 = 1.0;

/// The name Save as suggests, in the recordings folder.
pub(crate) const SUGGESTED_NAME: &str = "Recording";
/// The toasts (the failures to copy and save are Facet's).
pub const COPIED: &str = "Copied to clipboard";
/// See [`COPIED`].
pub const SAVED: &str = "File saved";
/// See [`COPIED`].
pub(crate) const FOLDER_FAILED: &str = "Couldn\u{2019}t open screen recordings folder";
/// See [`COPIED`].
pub(crate) const OPEN_FAILED: &str = "Couldn\u{2019}t open this file";
/// See [`COPIED`].
pub(crate) const SAVE_FAILED: &str = "Couldn\u{2019}t save that video";
/// See [`COPIED`].
pub(crate) const COPY_FAILED: &str = "Couldn\u{2019}t copy to clipboard";
/// See [`COPIED`].
pub(crate) const DELETE_FAILED: &str = "Couldn\u{2019}t delete that video";
/// The clip bar's busy text while a fragmented clip is remuxed before it plays (Facet's).
pub(crate) const PREPARING: &str = "Preparing…";
/// The trim handles' names (their tooltips).
pub(crate) const START_HANDLE: &str = "Start trim handle";
/// See [`START_HANDLE`].
pub(crate) const END_HANDLE: &str = "End trim handle";
/// The frames the trim strip shows side by side.
pub(crate) const STRIP_CELLS: usize = 12;

/// The window's class.
const CLASS: PCWSTR = w!("FacetClipWindow");
/// The longest a remux before playing may take.
const REMUX_LIMIT: Duration = Duration::from_secs(120);
/// The window shows by then even without its first frame (a slow open).
const SHOW_ANYWAY: Duration = Duration::from_millis(250);
/// How long after it shows the window's frames are traced for the log ([`OpenTrace`]).
const OPEN_TRACE: Duration = Duration::from_millis(500);
/// Layout, in DIPs: the content's padding, the plate's corners, the timeline's
/// row and the space above it, the space under the clip bar, the track's inset from the
/// plate's sides (half the thumb), the title bar.
const PAD_DIP: f32 = 16.0;
const PLATE_RADIUS_DIP: f32 = 8.0;
const TIMELINE_DIP: f32 = 24.0;
const TIMELINE_GAP_DIP: f32 = 8.0;
const BOTTOM_DIP: f32 = 8.0;
const TRACK_INSET_DIP: f32 = 10.0;
const TITLE_DIP: f32 = 32.0;
/// Trim mode: the strip's height, the room above it for the readouts (their
/// 24 DIP, 6 DIP above the accent line's 2, and 4 to spare), the space under it (the
/// playhead reaches 6 DIP past it), the track's inset (a handle's width).
const STRIP_DIP: f32 = 60.0;
const READOUT_ROOM_DIP: f32 = 36.0;
const STRIP_BELOW_DIP: f32 = 8.0;
const HANDLE_DIP: f32 = 14.0;
/// The textures a player takes turns with.
const PLAYER_TEXTURES: usize = 3;
/// The smallest client area, in DIPs: the clip bar whole, and some video.
const MIN_CLIENT_DIP: (f32, f32) = (640.0, 340.0);
/// The share of the work area a new window may take.
const SCREEN_SHARE: f32 = 0.8;
/// The play mark on the paused video: its disc and its glyph.
const MARK_DIP: f32 = 48.0;
const MARK_GLYPH_DIP: f32 = 20.0;
const MARK_DISC: [u8; 4] = [0x20, 0x20, 0x20, 0xb3];
/// Clip bar icon glyphs for cross-fade tracking (matching `snip_render::clip_bar`).
const PLAY_ICON: char = '\u{F5B0}';
const PAUSE_ICON: char = '\u{F8AE}';
const VOLUME_ICON: char = '\u{E767}';
const MUTE_ICON: char = '\u{E74F}';
/// Motion timings from the shared vocabulary: 83 ms state blend, 167 ms fast ease.
pub(super) const STATE_BLEND: Duration =
    Duration::from_millis(snip_geometry::design::motion::FASTER_MS);
pub(super) const FAST_EASE: Duration =
    Duration::from_millis(snip_geometry::design::motion::FAST_MS);
/// Room round the flyout and the tooltip for their shadows, in DIPs.
const SHADOW_DIP: f32 = 16.0;
/// The toast stands this far under the plate's top edge, less its gap, in DIPs.
const TOAST_INSET_DIP: f32 = 4.0;

/// A size or share eased on Fluent's `decelerate` curve (83 ms or 167 ms), shared with the
/// renderer's flyouts.
pub(super) use snip_render::ScalarBlend;

/// The clip bar and its state, shared between the window and the cross-fade that keeps
/// a copy of what shows: [`Appearing`] copies it on every change it is fed, and a shared
/// one is copied by a count.
type BarPair = Rc<(Bar, ClipBarState)>;

/// Feeds `bar` and `state` to `swap`, through `fed` (what it was fed last), which is made
/// again only when one of them changed.
fn feed_bar_swap(
    swap: &mut Appearing<BarPair>,
    fed: &mut BarPair,
    bar: &Bar,
    state: &ClipBarState,
    now: Instant,
) {
    if fed.0 != *bar || fed.1 != *state {
        *fed = Rc::new((bar.clone(), state.clone()));
    }
    swap.update(Some(fed), now);
}

/// How a flyout of `p` looks at `now` while it opens or closes: its opacity and its slide
/// each on its own curve; `None` in place, nothing once it has gone.
fn appear_of(p: &Presence, now: Instant) -> Option<Appear> {
    match p.at(now) {
        Some(a) => Some(a),
        None if p.shown() => None,
        None => Some(Appear {
            opacity: 0.0,
            slide: 0.0,
            reveal: 0.0,
        }),
    }
}

/// Sets `m`'s flyout motion to how a flyout of `p` looks at `now` ([`appear_of`]).
fn set_flyout_motion(m: &mut Motion, p: &Presence, now: Instant) {
    let a = appear_of(p, now);
    m.flyout_reveal = a.map(|a| a.opacity);
    m.flyout_slide = a.map(|a| a.slide);
}

/// Wakes the helper's loop from a worker thread.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// The window's title: "<file name> - Facet", as the editor's.
pub fn clip_title(path: &Path) -> String {
    match path.file_name() {
        Some(name) => format!("{} - Facet", name.to_string_lossy()),
        None => "Facet".to_owned(),
    }
}

const HELD_WHILE_PREPARING: &[ControlId] = &[
    ControlId::ClipCopy,
    ControlId::ClipSaveAs,
    ControlId::ClipShare,
];

fn hold(bar: &mut Bar, ids: &[ControlId], held: bool) {
    for c in &mut bar.controls {
        if ids.contains(&c.id) {
            if held {
                c.state = ControlState::Disabled;
            } else if c.state == ControlState::Disabled {
                c.state = ControlState::Normal;
            }
            if c.id == ControlId::ClipDelete {
                break;
            }
        }
    }
}

fn whole(size: Size) -> Rect {
    Rect {
        left: 0,
        top: 0,
        right: size.w as i32,
        bottom: size.h as i32,
    }
}

fn play_icon(playing: bool) -> char {
    if playing { PAUSE_ICON } else { PLAY_ICON }
}

fn mark_pressed(bar: &mut Bar, id: ControlId, keep_checked: bool) {
    if let Some(c) = bar
        .controls
        .iter_mut()
        .find(|c| c.id == id && (!keep_checked || c.state != ControlState::Checked))
    {
        c.state = ControlState::Pressed;
    }
}

fn bar_animations(bar: Option<&Bar>, animate: bool, now: Instant) -> BarAnimations {
    let mut anims = BarAnimations::new(animate);
    if let Some(bar) = bar {
        anims.bar_at_once(bar);
        anims.update(bar, None, now);
    }
    anims
}

/// A trim strip being decoded, held by its worker and the window. A stopped one keeps its
/// decoder on the media device until the worker returns, so what a closed window asks for
/// after its player ([`Closing`]) runs with the last of the two.
#[derive(Default)]
struct StripJob {
    stop: AtomicBool,
    give_back: OnceLock<Wake>,
}

impl Drop for StripJob {
    fn drop(&mut self) {
        if let Some(give_back) = self.give_back.get() {
            give_back();
        }
    }
}

/// A closed window's player and strip. The last decoder notifies the helper,
/// which decides when the media device can give memory back.
struct Closing {
    player: Option<Player>,
    strip: Option<Arc<StripJob>>,
    give_back: Option<Wake>,
}

impl Drop for Closing {
    fn drop(&mut self) {
        drop(self.player.take());
        match (self.give_back.take(), self.strip.take()) {
            (Some(give_back), None) => give_back(),
            // Run by whichever goes last: this reference, now, or the strip's worker.
            (Some(give_back), Some(strip)) => {
                let _ = strip.give_back.set(give_back);
            }
            (None, _) => {}
        }
    }
}

/// What the workers report.
enum Done {
    /// A fragmented clip is being remuxed.
    Remuxing,
    /// The player (on the renderer's device of that generation), or why there is none.
    Loaded(Result<Player, String>, Option<Resume>, u64),
    /// The file is on the clipboard, or why not.
    Copied(Result<(), ClipError>),
    /// The clip no longer exists at the path Copy would publish.
    Missing,
    ShareRead,
    /// Save as: `None` when cancelled.
    Saved(Option<bool>),
    /// Explorer opened on the file (or not).
    Folder(bool),
    /// The trim strip's decoded thumbnails for the clip at the path (decoded off-thread on
    /// an isolated D3D11 device), or why there are none.
    StripLoaded(Result<Vec<Bitmap>, &'static str>, u64, PathBuf),
    /// Trim job `id` has done this percent.
    TrimProgress(u64, u32),
    /// Trim job `id` has ended.
    Trimmed(u64, TrimEnd),
    /// GIF size estimate `id` has ended (`None`: cancelled or failed).
    GifEstimated(u64, Option<snip_media::GifSizes>),
    /// GIF job `id` (Export or Copy) has done this percent.
    GifProgress(u64, u8),
    /// GIF job `id` has ended.
    GifEnded(u64, gif::GifEnd),
    /// The work on the clip for Delete has ended; where the player was, to open it again.
    Deleted(DeleteEnd, Resume),
}

/// Which motion groups ran at the last frame, so each gets one final settled repaint.
#[derive(Debug, Default, Clone, Copy)]
struct Moving {
    bar: bool,
    flyout: bool,
    timeline: bool,
    mark: bool,
    image: bool,
    strip: bool,
    toast: bool,
}

/// An open clip window. Dropping it destroys the window and stops the player.
pub struct ClipWindow {
    state: Box<RefCell<State>>,
}

/// Cached formatted trim handle readouts: `(range, fps, [(time, frame); 2])`.
type TrimReadoutsCache = (TrimRange, u8, [(String, String); 2]);

struct State {
    hwnd: HWND,
    path: PathBuf,
    external: Option<Arc<ExternalSource>>,
    sharing: Option<snip_win::share::Job>,
    share_reads: usize,
    polling_share: bool,
    opening_trim: Option<Arc<std::fs::File>>,
    /// The clip a request asked for, held at its name until the next [`State::load`] ends.
    opening_held: Option<std::fs::File>,
    renderer: Rc<Renderer>,
    /// The renderer's generation the swap chain was made on.
    built_on: u64,
    target: Option<Target>,
    player: Option<Player>,
    loading: bool,
    /// The clip's frames, rate, picture size and length (once loaded).
    frames: u64,
    video: Size,
    duration_ms: u64,
    /// One image per texture slot of the player, and the one shown.
    images: Vec<(usize, Image)>,
    shown_image: Option<usize>,
    shown_texture: Option<ID3D11Texture2D>,
    /// The number of the frame on screen (set once its image exists).
    shown_frame: Option<u64>,
    /// A frame is on its way (after the open or a seek).
    awaiting: bool,
    /// The frame shown or sought.
    position: u64,
    playing: bool,
    muted: bool,
    volume: f32,
    scale: u32,
    client: Size,
    dark: bool,
    accent: [u8; 4],
    /// The contrast theme's generation this window last painted with
    /// ([`snip_render::contrast::heard`]).
    contrast_seen: u32,
    mica: bool,
    animate: bool,
    layout: ClipLayout,
    timeline: TimelineBar,
    bar: Bar,
    bar_state: ClipBarState,
    anims: BarAnimations,
    /// Clip bar <-> Trim bar cross-fade (`BLEND`, 83 ms decelerate).
    bar_swap: Appearing<BarPair>,
    /// The bar and its state as last fed to `bar_swap`: made again only when they change,
    /// so a paint that changes neither copies nothing.
    bar_fed: BarPair,
    /// Busy status ("Trimming N%", "Preparing…") fade (`TIP`, 167 ms linear).
    busy_presence: Presence,
    busy_ghost: Option<String>,
    /// Play/Pause and Volume/Mute glyph cross-fades (83 ms decelerate).
    glyphs: Looks<ControlId, char>,
    pointer: Option<Point>,
    tracking_leave: bool,
    pressed: Option<ControlId>,
    /// Dragging along the timeline: whether it played before.
    scrubbing: Option<bool>,
    timeline_hover: bool,
    /// Eased timeline track thickness (4 <-> 6 DIP) and thumb inner radius (6 <-> 7 <-> 5 DIP).
    timeline_track: ScalarBlend,
    timeline_thumb: ScalarBlend,
    /// Hovered trim handle, current states and per-handle hover/press blends (`[TrimStart, TrimEnd]`).
    handle_hover: Option<ControlId>,
    handle_states: [ControlState; 2],
    handle_looks: Looks<ControlId, ControlState>,
    flyout: Option<VolumeFlyout>,
    flyout_presence: Presence,
    flyout_anims: BarAnimations,
    volume_slider_hover: bool,
    volume_thumb: ScalarBlend,
    dragging_volume: bool,
    backdrop: Backdrop,
    toast: Option<ShownToast>,
    toast_backdrop: Backdrop,
    mark: HintOpacity,
    tip: Option<(Tooltip, Layer)>,
    tip_presence: Presence,
    tip_backdrop: Backdrop,
    tip_stale: bool,
    rest: Option<(ControlId, Instant)>,
    /// The tooltip showing (the timeline's moves with the pointer).
    tip_shown: Option<Tooltip>,
    /// The bar/row where a tooltip already showed: moving to another control inside it
    /// swaps the tooltip on the next frame without hover delay or fade flicker.
    tip_warm: Option<Rect>,
    /// Pending tooltip update coalesced to the next display frame (`tip_frame`).
    tip_dirty: bool,
    #[cfg(test)]
    tip_show: fn(HWND),
    hover_time: Duration,
    /// The control with the keyboard focus (Tab), its ring shown.
    focus: Option<ControlId>,
    /// A Save as dialog is open, or its copy runs.
    saving: bool,
    /// The clip is being moved to the Recycle Bin, its player let go.
    deleting: bool,
    /// The window has closed: its workers' results have nowhere to show.
    closing: Arc<AtomicBool>,
    /// Notify the helper once both decoders are gone.
    give_back: Option<Wake>,
    /// Trim mode, when on.
    trim: Option<TrimEdit>,
    /// The trim running (or, cancelled, winding down), and the next job's number.
    trim_job: Option<TrimJob>,
    jobs: u64,
    /// The trim strip's frames (uploaded once from off-thread decoded bitmaps), and the
    /// decode in flight, until it answers even when stopped.
    thumbs: Vec<Image>,
    strip_job: Option<Arc<StripJob>>,
    /// The strip's frames fade in (`TIP`, 167 ms linear) on cached re-entry and after upload.
    strip_presence: Presence,
    /// Trim mode's coming and going, and how far its layout is from the clip's (0.0) to
    /// the strip's (1.0); the range the strip shows as it goes.
    trim_presence: Presence,
    layout_k: f32,
    leaving: Option<TrimRange>,
    /// An Apply waits for a cancelled trim to wind down.
    apply_queued: Option<ClipTicket>,
    /// The GIF panel (and its too-long dialog), its motion and its workers' seams.
    gif: gif::GifUi,
    /// Delete's question when the Recycle Bin cannot take the clip.
    delete_ask: delete_ask::DeleteAsk,
    parts: Vec<Rect>,
    whole: bool,
    tx: Sender<Done>,
    rx: Receiver<Done>,
    wake: Wake,
    opened: Instant,
    shown: bool,
    /// The window showed its empty plate before the first frame was there (a slow open):
    /// that frame fades in (`TIP`, 167 ms linear); settled when shown with its frame.
    first_image: Presence,
    /// The recording's first frame, standing in for the clip while its file is finished
    /// ([`ClipWindow::open_ahead`]); the player's first frame fades in over it.
    stand_in: Option<Image>,
    /// The stand-in and the time recorded, to show at the next frame: after the record bar's
    /// first frame of its leave.
    stand_in_due: Option<(ID3D11Texture2D, u64)>,
    /// Made at the Stop and the clip's file not closed yet: it shows only with a stand-in.
    ahead: bool,
    /// Shown before the clip can play: Copy and Save as wait, as while a clip is prepared.
    not_ready: bool,
    /// Play was pressed before the clip could play: it plays once it can.
    play_queued: bool,
    /// When the recording was stopped, for a window made then (the log).
    stopped_at: Option<Instant>,
    open_trace: OpenTrace,
    first_frame_logged: bool,
    /// Consecutive vblanks deferred while waiting for the visible swap chain's waitable.
    paint_deferred: u8,
    /// Cached formatted trim handle readouts to avoid 4 heap `format!` allocations per frame
    /// during trim-mode animations.
    trim_readouts_cache: Option<TrimReadoutsCache>,
    /// Which motion groups ran at the last frame.
    moving: Moving,
    closed: bool,
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    snip_win::invalidate_monitors_if_changed(msg, wp.0);
    // SAFETY: GWLP_USERDATA is 0 or the pointer `ClipWindow` stored: its `RefCell<State>`,
    // which outlives the window's use of it (cleared before the window is destroyed and the
    // state freed). All of this runs on the thread that owns both.
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<State>;
        if msg == WM_DPICHANGED
            && let Some(cell) = ptr.as_ref()
        {
            let Some(change) = snip_win::message_data::dpi_change(wp, lp) else {
                return LRESULT(0);
            };
            if let Ok(mut s) = cell.try_borrow_mut() {
                s.scale = change.scale;
            }
            if let Some(r) = change.place {
                // With the state free, so the WM_GETMINMAXINFO and WM_SIZE this sends reach it.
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
            if let Ok(mut s) = cell.try_borrow_mut() {
                s.rescaled();
            }
            return LRESULT(0);
        }
        if let Some(cell) = ptr.as_ref()
            && let Ok(mut s) = cell.try_borrow_mut()
            && let Some(result) = s.handle(msg, wp, lp)
        {
            return result;
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

impl State {
    fn new(
        hwnd: HWND,
        renderer: Rc<Renderer>,
        path: PathBuf,
        wake: Wake,
        opened: Instant,
        external: bool,
    ) -> Result<State, WinError> {
        let dark = snip_win::is_dark_mode();
        let mica = mica_or_solid(hwnd.0 as isize, dark);
        let scale = frame_scale(hwnd.0 as isize);
        let client = frame_client_size(hwnd.0 as isize);
        let target = renderer.for_paced_window(hwnd.0 as isize, true)?;
        let animate = snip_win::animations_enabled();
        let (glyphs, handle_looks) = initial_looks(animate, opened);
        let (tx, rx) = mpsc::channel();
        let layout = clip_layout(client, scale);
        // A clip of the temporary recordings folder (auto-save off) was never saved: its bar
        // has no folder and no Delete.
        let temporary = !external
            && crate::link::data_dir()
                .is_some_and(|data| snip_ipc::is_temporary_clip(&path, &data));
        let bar_state = ClipBarState {
            playing: false,
            muted: false,
            position_ms: 0,
            duration_ms: 0,
            trimming: false,
            busy: None,
            kept_ms: 0,
            kept_frames: 0,
            temporary,
        };
        let mut bar = clip_bar(layout.bar, scale, &bar_state);
        file_actions(&mut bar, external, false, false);
        let mut anims = BarAnimations::new(animate);
        anims.bar_at_once(&bar);
        let mut bar_swap = Appearing::new(BLEND, animate, |a: &BarPair, b| {
            a.1.trimming == b.1.trimming
        });
        let bar_fed = Rc::new((bar.clone(), bar_state.clone()));
        bar_swap.show_at_once(&bar_fed);
        Ok(State {
            hwnd,
            path,
            external: external.then(Default::default),
            sharing: None,
            share_reads: 0,
            polling_share: false,
            opening_trim: None,
            opening_held: None,
            built_on: renderer.generation(),
            renderer,
            target: Some(target),
            player: None,
            loading: false,
            frames: 0,
            video: Size { w: 0, h: 0 },
            duration_ms: 0,
            images: Vec::new(),
            shown_image: None,
            shown_texture: None,
            shown_frame: None,
            awaiting: false,
            position: 0,
            playing: false,
            muted: false,
            volume: START_VOLUME,
            scale,
            client,
            dark,
            accent: snip_render::contrast::accent_for_theme(dark),
            contrast_seen: snip_render::contrast::generation(),
            mica,
            animate,
            timeline: timeline_bar(layout.timeline, 1, 0, None),
            layout,
            bar,
            bar_state,
            anims,
            bar_swap,
            bar_fed,
            busy_presence: Presence::new(TIP, animate),
            busy_ghost: None,
            glyphs,
            pointer: None,
            tracking_leave: false,
            pressed: None,
            scrubbing: None,
            timeline_hover: false,
            timeline_track: ScalarBlend::new(4.0, STATE_BLEND),
            timeline_thumb: ScalarBlend::new(6.0, STATE_BLEND),
            handle_hover: None,
            handle_states: [ControlState::Normal; 2],
            handle_looks,
            flyout: None,
            flyout_presence: Presence::new(FLYOUT, animate),
            flyout_anims: BarAnimations::new(animate),
            volume_slider_hover: false,
            volume_thumb: ScalarBlend::new(6.0, STATE_BLEND),
            dragging_volume: false,
            backdrop: Backdrop::new(0.0),
            toast: None,
            toast_backdrop: Backdrop::new(0.0),
            mark: HintOpacity {
                from: 0.0,
                to: 0.0,
                since: opened,
            },
            tip: None,
            tip_presence: Presence::new(TIP, animate),
            tip_backdrop: Backdrop::new(0.0),
            tip_stale: false,
            rest: None,
            tip_shown: None,
            tip_warm: None,
            tip_dirty: false,
            #[cfg(test)]
            tip_show: snip_render::window::transient::show,
            hover_time: snip_win::mouse_hover_time(),
            focus: None,
            saving: false,
            deleting: false,
            closing: Arc::new(AtomicBool::new(false)),
            give_back: None,
            trim: None,
            trim_job: None,
            jobs: 0,
            thumbs: Vec::new(),
            strip_job: None,
            strip_presence: Presence::shown_at_once(TIP, animate),
            trim_presence: Presence::new(UNFOLD, animate),
            layout_k: 0.0,
            leaving: None,
            apply_queued: None,
            gif: gif::GifUi::new(animate),
            delete_ask: delete_ask::DeleteAsk::new(animate),
            parts: Vec::new(),
            whole: true,
            tx,
            rx,
            wake,
            opened,
            shown: false,
            first_image: Presence::shown_at_once(TIP, animate),
            stand_in: None,
            stand_in_due: None,
            ahead: false,
            not_ready: false,
            play_queued: false,
            stopped_at: None,
            open_trace: OpenTrace::default(),
            first_frame_logged: false,
            paint_deferred: 0,
            trim_readouts_cache: None,
            moving: Moving::default(),
            closed: false,
        })
    }

    fn px(&self, dip: f32) -> i32 {
        dip_to_px(dip, self.scale)
    }

    /// The client area, from its top left.
    fn client_rect(&self) -> Rect {
        whole(self.client)
    }
}

/// The toast's text measured, or estimated when it cannot be.
fn measured(renderer: &Renderer, text: &str, scale: u32) -> (ToastText, u32) {
    let t = measure_toast_text(renderer, text, scale).unwrap_or_else(|e| {
        warn!("clip: cannot measure the toast's text: {e}");
        ToastText::line(text.chars().count() as f32 * dip_to_px(7.5, scale) as f32)
    });
    (t, scale)
}

#[cfg(test)]
pub(crate) fn hold_cancelled_strip(give_back: Option<Wake>) -> impl FnOnce() {
    let worker = Arc::new(StripJob::default());
    worker.stop.store(true, Ordering::Release);
    // The player shutdown has finished. The thumbnail worker is still in a read.
    drop(Closing {
        player: None,
        strip: Some(Arc::clone(&worker)),
        give_back,
    });
    move || drop(worker)
}

#[cfg(test)]
mod tests;
