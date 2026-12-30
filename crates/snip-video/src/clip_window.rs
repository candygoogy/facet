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
    Appear, Appearing, BLEND, Backdrop, Bar, BarAnimations, BarToast, CLIP_ROW_DIP, Category,
    ClipBarState, ClipLook, ControlId, ControlState, DIALOG, FLYOUT, ICON_FONT, Image, Motion,
    Painter, Presence, Renderer, TIP, Target, TextAlign, TextStyle, TimelineBar, TimelineView,
    ToastAnchor, ToastKind, ToastMessage, ToastSide, ToastText, Tooltip, UNFOLD, VolumeFlyout,
    bar_toast, bar_toast_rect, bar_toast_replaced, clip_bar, decelerate, decelerate_inverse,
    format_elapsed, format_exact, measure_toast_text, paint_bar_toast, paint_bar_toast_replacing,
    paint_tooltip_with, replace_progress, timeline_bar, toast_gone, toast_leaves, toast_moving,
    tooltip_above, tooltip_for, volume_flyout,
};
use snip_win::{RecycleError, WinError};
use tracing::{info, warn};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Graphics::Gdi::{ClientToScreen, ValidateRect};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
    VK_CONTROL, VK_DELETE, VK_ESCAPE, VK_LEFT, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetCursorPos, GetWindowLongPtrW,
    IsWindowVisible, MINMAXINFO, SW_HIDE, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOZORDER,
    SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow, WM_CAPTURECHANGED, WM_CLOSE,
    WM_DPICHANGED, WM_ERASEBKGND, WM_GETMINMAXINFO, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_PAINT, WM_SETTINGCHANGE, WM_SIZE, WM_SYSCOLORCHANGE, WM_THEMECHANGED,
    WS_EX_APPWINDOW, WS_EX_NOREDIRECTIONBITMAP, WS_OVERLAPPEDWINDOW,
};
use windows::core::{HSTRING, Interface, PCWSTR, w};

use crate::layer::{Layer, MAX_FRAME_DEFERS, fade_due};

mod delete_ask;
mod gif;
mod temp_work;
mod trimming;

pub use gif::{Clipboard, GifSeams, SaveDialog};
pub use temp_work::{
    SAVE_STALL, cut_temp_work, notices_open, saves_holding, sweep_leftovers, temp_work_cut,
    temp_work_running,
};
use temp_work::{SaveGuard, TempWorker, copy_through_temp, say_not_saved};
#[cfg(test)]
use trimming::{PendingTrim, report_trim};
use trimming::{TrimEdit, TrimEnd, TrimJob, is_handle};
pub use trimming::{
    apply_now, drag_trim, entry_focus, exact_ms, focus_lead_for, handle_target, hold_apply,
    kept_of, min_kept_frames, place_trimmed, run_trim, seek_frame_at, strip_frames,
    too_short_to_trim, trim_key, trim_progress, trim_readouts, trimmed_path, trimmed_path_with,
    trimming_text,
};

/// The clip opens paused on its first frame, at full volume.
pub const PLAY_ON_OPEN: bool = false;
/// See [`PLAY_ON_OPEN`].
pub const START_VOLUME: f32 = 1.0;

/// The name Save as suggests, in the recordings folder.
pub const SUGGESTED_NAME: &str = "Recording";
/// The toasts (the failures to copy and save are Facet's).
pub const COPIED: &str = "Copied to clipboard";
/// See [`COPIED`].
pub const SAVED: &str = "File saved";
/// See [`COPIED`].
pub const FOLDER_FAILED: &str = "Couldn\u{2019}t open screen recordings folder";
/// See [`COPIED`].
pub const OPEN_FAILED: &str = "Couldn\u{2019}t open this file";
/// See [`COPIED`].
pub const SAVE_FAILED: &str = "Couldn\u{2019}t save that video";
/// See [`COPIED`].
pub const COPY_FAILED: &str = "Couldn\u{2019}t copy to clipboard";
/// See [`COPIED`].
pub const DELETE_FAILED: &str = "Couldn\u{2019}t delete that video";
/// The clip bar's busy text while a fragmented clip is remuxed before it plays (Facet's).
pub const PREPARING: &str = "Preparing…";
/// The clip bar's busy text while a trim runs ("{0}": the percent done).
pub const TRIMMING: &str = "Trimming {0}%";
/// The trim handles' names (their tooltips).
pub const START_HANDLE: &str = "Start trim handle";
/// See [`START_HANDLE`].
pub const END_HANDLE: &str = "End trim handle";
/// The frames the trim strip shows side by side.
pub const STRIP_CELLS: usize = 12;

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
/// The play mark on the paused video: its disc, its glyph, its fade ([`FAST_EASE`]).
const MARK_DIP: f32 = 48.0;
const MARK_GLYPH_DIP: f32 = 20.0;
const MARK_FADE: Duration = FAST_EASE;
const MARK_DISC: [u8; 4] = [0x20, 0x20, 0x20, 0xb3];
const PLAY_GLYPH: char = '\u{F5B0}';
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

/// One icon button's glyph cross-fading over [`STATE_BLEND`] (83 ms decelerate).
#[derive(Debug, Clone, Copy)]
pub(super) struct GlyphSwap {
    from: char,
    to: char,
    since: Option<Instant>,
}

impl GlyphSwap {
    pub(super) const fn new(glyph: char) -> GlyphSwap {
        GlyphSwap {
            from: glyph,
            to: glyph,
            since: None,
        }
    }

    pub(super) fn snap(&mut self, glyph: char) {
        self.from = glyph;
        self.to = glyph;
        self.since = None;
    }

    pub(super) fn set(&mut self, glyph: char, now: Instant, animate: bool) {
        if glyph == self.to {
            return;
        }
        if !animate {
            self.snap(glyph);
            return;
        }
        let since = match self.since {
            Some(s) if glyph == self.from => {
                let elapsed = now.saturating_duration_since(s);
                if elapsed < STATE_BLEND {
                    let reached = decelerate(elapsed.as_secs_f32() / STATE_BLEND.as_secs_f32());
                    let back = STATE_BLEND.mul_f32(decelerate_inverse(1.0 - reached));
                    now.checked_sub(back).unwrap_or(now)
                } else {
                    now
                }
            }
            _ => now,
        };
        self.from = self.to;
        self.to = glyph;
        self.since = Some(since);
    }

    pub(super) fn fade_at(&self, now: Instant, animate: bool) -> Option<(char, f32)> {
        let since = self.since.filter(|_| animate && self.from != self.to)?;
        let elapsed = now.saturating_duration_since(since);
        if elapsed >= STATE_BLEND {
            return None;
        }
        let k = decelerate(elapsed.as_secs_f32() / STATE_BLEND.as_secs_f32());
        (k < 1.0).then_some((self.from, k))
    }

    pub(super) fn running(&self, now: Instant, animate: bool) -> bool {
        self.fade_at(now, animate).is_some()
    }
}

/// One control's look blending over [`STATE_BLEND`] (83 ms decelerate), reversible.
#[derive(Debug, Clone, Copy)]
pub(super) struct StateBlend {
    from: ControlState,
    to: ControlState,
    since: Option<Instant>,
}

impl StateBlend {
    pub(super) const fn new(state: ControlState) -> StateBlend {
        StateBlend {
            from: state,
            to: state,
            since: None,
        }
    }

    pub(super) fn snap(&mut self, state: ControlState) {
        self.from = state;
        self.to = state;
        self.since = None;
    }

    pub(super) fn set(&mut self, state: ControlState, now: Instant, animate: bool) -> bool {
        if state == self.to {
            return false;
        }
        if !animate || snip_render::button_pace(self.to, state).is_zero() {
            self.snap(state);
            return true;
        }
        let since = match self.since {
            Some(s) if state == self.from => {
                let elapsed = now.saturating_duration_since(s);
                if elapsed < STATE_BLEND {
                    let reached = decelerate(elapsed.as_secs_f32() / STATE_BLEND.as_secs_f32());
                    let back = STATE_BLEND.mul_f32(decelerate_inverse(1.0 - reached));
                    now.checked_sub(back).unwrap_or(now)
                } else {
                    now
                }
            }
            _ => now,
        };
        self.from = self.to;
        self.to = state;
        self.since = Some(since);
        true
    }

    pub(super) fn state(&self) -> ControlState {
        self.to
    }

    pub(super) fn blend_at(&self, now: Instant, animate: bool) -> Option<(ControlState, f32)> {
        let since = self.since.filter(|_| animate && self.from != self.to)?;
        let elapsed = now.saturating_duration_since(since);
        if elapsed >= STATE_BLEND {
            return None;
        }
        let k = decelerate(elapsed.as_secs_f32() / STATE_BLEND.as_secs_f32());
        (k < 1.0).then_some((self.from, k))
    }

    pub(super) fn running(&self, now: Instant, animate: bool) -> bool {
        self.blend_at(now, animate).is_some()
    }
}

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

/// The play mark on the paused video: a disc of radius `r` around `c` with the play glyph
/// (`glyph` pixels) in it, blended at `opacity`. The fade's layer is made no larger than
/// the disc and its antialiased edge: unbounded, Direct2D made it the size of the whole
/// clip window on every paint of the paused video, at rest too.
fn paint_play_mark(p: &mut Painter<'_>, c: PointF, r: f32, glyph: f32, opacity: f32) {
    let edge = r + 2.0;
    let around = RectF {
        left: c.x - edge,
        top: c.y - edge,
        right: c.x + edge,
        bottom: c.y + edge,
    };
    p.opacity_within(around, opacity, |p| paint_play_mark_opaque(p, c, r, glyph));
}

/// What [`paint_play_mark`] blends: the disc and its glyph at full opacity.
fn paint_play_mark_opaque(p: &mut Painter<'_>, c: PointF, r: f32, glyph: f32) {
    p.fill_ellipse(c, r, r, MARK_DISC);
    let style = TextStyle {
        family: ICON_FONT,
        size: glyph,
        weight: 400,
        align: TextAlign::Center,
    };
    let mut buf = [0u8; 4];
    p.text(
        PLAY_GLYPH.encode_utf8(&mut buf),
        RectF {
            left: c.x - r,
            top: c.y - r,
            right: c.x + r,
            bottom: c.y + r,
        },
        &style,
        [0xff, 0xff, 0xff, 0xff],
    );
}

/// A [`Presence`] starting shown and settled (opacity 1.0, not running), still ready to
/// fade out when `set(false, now)` is called.
pub(super) fn settled_presence(category: Category, animate: bool, now: Instant) -> Presence {
    let mut p = Presence::new(category, animate);
    let past = now.checked_sub(Duration::from_secs(1)).unwrap_or(now);
    p.set(true, past);
    p
}

/// How far `p` is into its opening as `ClipLook`'s motion wants it: `None` once settled
/// in, 0.0 once gone.
fn reveal_of(p: &Presence, now: Instant) -> Option<f32> {
    appear_of(p, now).map(|a| a.opacity)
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

/// A flyout that slides on whole pixels as it opens (the volume flyout, the GIF panel): a
/// [`FLYOUT`] presence, whose opening slide lands as every flyout's does (4 DIPs past its
/// place, stopping there), in place about 35 ms in, early in its fade. The landing lives in
/// the presence, so a flyout closed half-way leaves from the slide it showed.
#[derive(Debug, Clone, Copy)]
pub(super) struct SlideFlyout {
    presence: Presence,
}

impl SlideFlyout {
    /// Not shown. `animate` is Windows' "Animation effects" setting.
    pub(super) fn new(animate: bool) -> SlideFlyout {
        SlideFlyout {
            presence: Presence::new(FLYOUT, animate),
        }
    }

    /// Its presence, for what reads its opacity alone.
    pub(super) fn presence(&self) -> &Presence {
        &self.presence
    }

    /// Whether it shows (or is on its way in).
    pub(super) fn shown(&self) -> bool {
        self.presence.shown()
    }

    /// Windows' "Animation effects" turned `on` or off ([`Presence::set_enabled`]).
    pub(super) fn set_enabled(&mut self, on: bool) {
        self.presence.set_enabled(on);
    }

    /// Whether it still moves at `now`.
    pub(super) fn running(&self, now: Instant) -> bool {
        self.presence.running(now)
    }

    /// It begins to open (`true`) or to close at `now`, from how it looks then.
    pub(super) fn set(&mut self, shown: bool, now: Instant) {
        self.presence.set(shown, now);
    }

    /// Sets `m`'s flyout motion to how it looks at `now` ([`set_flyout_motion`]).
    pub(super) fn set_motion(&self, m: &mut Motion, now: Instant) {
        set_flyout_motion(m, &self.presence, now);
    }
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

/// What a key or a button of the clip window asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipAction {
    /// Play or pause (Space, Play).
    PlayPause,
    /// One frame back (Left).
    StepBack,
    /// One frame on (Right).
    StepForward,
    /// Mute or unmute (M, Mute).
    Mute,
    /// Open or close the volume flyout (Volume).
    Volume,
    /// Trim mode (Ctrl+E, Trim).
    Trim,
    /// Trim mode's Apply (Enter): the kept part into a new file beside the original.
    TrimApply,
    /// Trim mode's Cancel (Esc): out of trim mode, a running trim stopped.
    TrimCancel,
    /// The GIF panel (Ctrl+G, Create GIF).
    Gif,
    /// The file on the clipboard (Ctrl+C, Copy).
    Copy,
    /// Save as (Ctrl+S, Save as).
    SaveAs,
    /// Hand the finished clip to Windows Share.
    Share,
    /// Explorer on the file (the folder button).
    OpenFolder,
    /// The file to the Recycle Bin and the window closed (the Delete key, Delete).
    Delete,
}

/// The action of key `vk` with Ctrl down or not. A key held down (`repeat`, Windows'
/// auto-repeat) steps frame after frame and does nothing else again.
pub fn clip_key(vk: u16, ctrl: bool, repeat: bool) -> Option<ClipAction> {
    let action = match (vk, ctrl) {
        (v, false) if v == VK_SPACE.0 => ClipAction::PlayPause,
        (v, false) if v == VK_LEFT.0 => ClipAction::StepBack,
        (v, false) if v == VK_RIGHT.0 => ClipAction::StepForward,
        (0x4d, false) => ClipAction::Mute,
        (0x45, true) => ClipAction::Trim,
        (0x47, true) => ClipAction::Gif,
        (0x43, true) => ClipAction::Copy,
        (0x53, true) => ClipAction::SaveAs,
        (v, false) if v == VK_DELETE.0 => ClipAction::Delete,
        _ => return None,
    };
    let steps = matches!(action, ClipAction::StepBack | ClipAction::StepForward);
    (!repeat || steps).then_some(action)
}

/// The control that takes the keyboard focus after `from` with Tab (before it with
/// Shift+Tab, `backwards`): the timeline's (`lead`: its thumb with a clip loaded, the trim
/// handles in trim mode), then the clip bar's enabled buttons from left to right, round
/// again. From no focus, the first (the last backwards).
pub fn next_clip_focus(
    bar: &Bar,
    lead: &[ControlId],
    from: Option<ControlId>,
    backwards: bool,
) -> Option<ControlId> {
    let order: Vec<ControlId> = lead
        .iter()
        .copied()
        .chain(
            bar.controls
                .iter()
                .filter(|c| c.state != ControlState::Disabled)
                .map(|c| c.id),
        )
        .collect();
    let n = order.len();
    let at = from.and_then(|id| order.iter().position(|o| *o == id));
    let i = match (at, backwards) {
        (None, false) => 0,
        (None, true) => n.checked_sub(1)?,
        (Some(i), false) => (i + 1) % n,
        (Some(i), true) => (i + n - 1) % n,
    };
    order.get(i).copied()
}

/// Copy and Save as wait while the clip is prepared (`preparing`: a fragmented clip is
/// being remuxed in place, and its file is half-written meanwhile).
pub fn hold_while_preparing(bar: &mut Bar, preparing: bool) {
    for c in &mut bar.controls {
        if matches!(
            c.id,
            ControlId::ClipCopy | ControlId::ClipSaveAs | ControlId::ClipShare
        ) {
            if preparing {
                c.state = ControlState::Disabled;
            } else if c.state == ControlState::Disabled {
                c.state = ControlState::Normal;
            }
        }
    }
}

/// Delete waits (`held`: the file is being prepared, opened, saved elsewhere or deleted).
pub fn hold_delete(bar: &mut Bar, held: bool) {
    if let Some(c) = bar
        .controls
        .iter_mut()
        .find(|c| c.id == ControlId::ClipDelete)
    {
        if held {
            c.state = ControlState::Disabled;
        } else if c.state == ControlState::Disabled {
            c.state = ControlState::Normal;
        }
    }
}

/// How a Delete's work on the file ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteEnd {
    /// The clip is gone: in the Recycle Bin, or deleted for good once the user said so.
    Gone,
    /// The Recycle Bin cannot take the clip (turned off for its drive, or the clip too big
    /// for it): nothing was deleted, and the window asks before deleting it for good.
    NoRecycleBin,
    /// Not deleted for another reason, such as the file being in use.
    Failed,
}

/// What the window does after a Delete's step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteNext {
    /// The clip is gone: the window closes as the user's close does.
    Close,
    /// Asks whether to delete the clip for good, its player still let go.
    Ask,
    /// Opens the clip again where it was; `toast` says the delete failed.
    Reopen {
        /// The "Couldn't delete that video" toast shows.
        toast: bool,
    },
}

/// The window's next step once the work on the file has ended as `end`.
pub fn delete_next(end: DeleteEnd) -> DeleteNext {
    match end {
        DeleteEnd::Gone => DeleteNext::Close,
        DeleteEnd::NoRecycleBin => DeleteNext::Ask,
        DeleteEnd::Failed => DeleteNext::Reopen { toast: true },
    }
}

/// The window's next step once the question is answered: Delete (`for_good`) removes the
/// clip on a worker, which ends as [`delete_next`] says; Cancel opens it again, quietly.
pub fn answer_next(for_good: bool) -> Option<DeleteNext> {
    (!for_good).then_some(DeleteNext::Reopen { toast: false })
}

/// Deletes a file for good (`std::fs::remove_file`, or a test's fake).
pub type RemoveFile<'a> = &'a dyn Fn(&Path) -> std::io::Result<()>;

/// Removes the file at `path` for good, through `remove`, its players let go already.
pub fn delete_for_good(path: &Path, remove: RemoveFile<'_>) -> DeleteEnd {
    match remove(path) {
        Ok(()) => {
            info!("clip: deleted for good");
            DeleteEnd::Gone
        }
        Err(e) => {
            warn!("clip: cannot delete the clip: {e}");
            DeleteEnd::Failed
        }
    }
}

/// Deletes the clip at `path`, off the window's thread: `release` lets go of the file first
/// (the players' drops, which wait for their threads), then `recycle` moves it to the
/// Recycle Bin. Where the Recycle Bin cannot take it, `for_good` removes it when the user
/// has already said Delete to that in this window; otherwise nothing is deleted and the
/// window asks.
pub fn delete_clip(
    path: &Path,
    release: impl FnOnce(),
    recycle: &dyn Fn(&Path) -> Result<(), RecycleError>,
    for_good: Option<RemoveFile<'_>>,
) -> DeleteEnd {
    release();
    match recycle(path) {
        Ok(()) => {
            info!("clip: moved to the Recycle Bin");
            DeleteEnd::Gone
        }
        Err(RecycleError::NoRecycleBin) => {
            info!("clip: the Recycle Bin cannot take the clip");
            match for_good {
                Some(remove) => delete_for_good(path, remove),
                None => DeleteEnd::NoRecycleBin,
            }
        }
        Err(RecycleError::Failed(e)) => {
            warn!("clip: cannot move the clip to the Recycle Bin: {e}");
            DeleteEnd::Failed
        }
    }
}

/// The time under the pointer on the timeline, to the hundredth: "0:18.40", "1:02:03.07".
pub fn timeline_time(ms: u64) -> String {
    format!("{}.{:02}", format_elapsed(ms), (ms % 1000) / 10)
}

/// The timeline's tooltip, in the pixels of `row` (the timeline's row) and `bounds`:
/// `ms` (the time of the frame a click at the pointer's `x` seeks to, to the hundredth)
/// centred over the pointer, held to the track's ends, above the row, kept inside
/// `bounds`.
pub fn timeline_tooltip(row: Rect, x: i32, ms: u64, scale: u32, bounds: Rect) -> Tooltip {
    let x = x.clamp(row.left, row.right.max(row.left));
    tooltip_above(timeline_time(ms), x, (row.top, row.bottom), scale, bounds)
}

/// Drops `value` on a thread of its own, so the window's thread never waits for it: a
/// player, whose drop joins its Media Foundation thread (as the helper ends its recorder).
fn drop_elsewhere<T: Send + 'static>(name: &str, value: T) {
    let spawned = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || drop(value));
    if let Err(e) = spawned {
        // The value went with the closure, dropped here.
        warn!("clip: no thread for {name} ({e}); dropped here");
    }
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

/// Whether the window does `a` for its clip: a temporary clip (auto-save off) was never
/// saved, so it has no folder to open and nothing to delete (its copy goes by itself after
/// a day), and the Delete key does nothing for it either.
pub fn offered(a: ClipAction, temporary: bool) -> bool {
    !(temporary && matches!(a, ClipAction::OpenFolder | ClipAction::Delete))
}

// The clipboard, Save as and Share use precisely the same file the player
// shows. An Explorer view never offers Delete, even via the keyboard.
fn file_actions(bar: &mut Bar, external: bool, loaded: bool, ready: bool) {
    if external {
        bar.controls.retain(|c| c.id != ControlId::ClipDelete);
        if let Some(folder) = bar
            .controls
            .iter_mut()
            .find(|c| c.id == ControlId::ClipFolder)
        {
            folder.tooltip = "Open folder";
            folder.state = if loaded {
                ControlState::Normal
            } else {
                ControlState::Disabled
            };
            let by = bar.rect.right - folder.rect.right;
            for c in &mut bar.controls {
                if matches!(
                    c.id,
                    ControlId::ClipTrim
                        | ControlId::ClipGif
                        | ControlId::ClipCopy
                        | ControlId::ClipSaveAs
                        | ControlId::ClipShare
                        | ControlId::ClipFolder
                ) {
                    c.rect = c.rect.translate(by, 0);
                }
            }
        }
    }
    if !ready
        && let Some(c) = bar
            .controls
            .iter_mut()
            .find(|c| c.id == ControlId::ClipShare)
    {
        c.state = ControlState::Disabled;
    }
}

/// The action of the clip bar's (or the volume flyout's) button `id`.
pub fn action_of(id: ControlId) -> Option<ClipAction> {
    Some(match id {
        ControlId::ClipPlay => ClipAction::PlayPause,
        ControlId::ClipMute => ClipAction::Mute,
        ControlId::ClipVolume => ClipAction::Volume,
        ControlId::ClipTrim => ClipAction::Trim,
        ControlId::ClipGif => ClipAction::Gif,
        ControlId::ClipCopy => ClipAction::Copy,
        ControlId::ClipSaveAs => ClipAction::SaveAs,
        ControlId::ClipShare => ClipAction::Share,
        ControlId::ClipFolder => ClipAction::OpenFolder,
        ControlId::ClipDelete => ClipAction::Delete,
        ControlId::TrimApply => ClipAction::TrimApply,
        ControlId::TrimCancel => ClipAction::TrimCancel,
        _ => return None,
    })
}

/// Where the window's parts are, client pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClipLayout {
    /// The video's black plate.
    pub plate: Rect,
    /// The timeline's track (its row's height; the thumb overhangs its ends).
    pub timeline: Rect,
    /// The clip bar's row.
    pub bar: Rect,
}

/// The layout of a client area `client` at `scale` percent: the plate at the top, the
/// timeline, the clip bar at the bottom, all inside the padding.
pub fn clip_layout(client: Size, scale: u32) -> ClipLayout {
    clip_layout_for(client, scale, 0.0)
}

/// [`clip_layout`] on its way to trim mode's (`k`, 0.0 to 1.0): the trim strip in the
/// timeline's place, taller, with room above it for its readouts and at its sides for its
/// handles. Each part moves from the one layout to the other with `k`.
pub fn clip_layout_for(client: Size, scale: u32, k: f32) -> ClipLayout {
    let px = |dip: f32| dip_to_px(dip, scale);
    let k = k.clamp(0.0, 1.0);
    let mix = |from: f32, to: f32| from + (to - from) * k;
    let (w, h) = (client.w as i32, client.h as i32);
    let pad = px(PAD_DIP);
    let right = (w - pad).max(pad);
    let bar_bottom = (h - px(BOTTOM_DIP)).max(pad);
    let bar_top = bar_bottom - px(CLIP_ROW_DIP);
    let timeline_bottom = bar_top - px(mix(0.0, STRIP_BELOW_DIP));
    let timeline_top = timeline_bottom - px(mix(TIMELINE_DIP, STRIP_DIP));
    let plate_bottom = timeline_top - px(mix(TIMELINE_GAP_DIP, READOUT_ROOM_DIP));
    let inset = px(mix(TRACK_INSET_DIP, HANDLE_DIP));
    let plate_bottom = plate_bottom.max(pad);
    ClipLayout {
        plate: Rect {
            left: pad,
            top: pad,
            right,
            bottom: plate_bottom,
        },
        timeline: Rect {
            left: pad + inset,
            top: timeline_top,
            right: (right - inset).max(pad + inset),
            bottom: timeline_bottom,
        },
        bar: Rect {
            left: pad,
            top: bar_top,
            right,
            bottom: bar_bottom,
        },
    }
}

/// The video `video` fitted inside `plate`, its aspect kept, centred, on whole pixels.
pub fn fit_video(plate: Rect, video: Size) -> Rect {
    let (pw, ph) = (plate.width() as f32, plate.height() as f32);
    if video.w == 0 || video.h == 0 || pw <= 0.0 || ph <= 0.0 {
        return plate;
    }
    let k = (pw / video.w as f32).min(ph / video.h as f32);
    let (w, h) = (
        (video.w as f32 * k).round() as i32,
        (video.h as f32 * k).round() as i32,
    );
    let left = plate.left + (plate.width() as i32 - w) / 2;
    let top = plate.top + (plate.height() as i32 - h) / 2;
    Rect {
        left,
        top,
        right: left + w,
        bottom: top + h,
    }
}

/// The client area for a video `video` on a work area `work` at `scale` percent: the video
/// at one pixel per pixel, smaller to fit [`SCREEN_SHARE`] of the work area, never under
/// [`MIN_CLIENT_DIP`].
pub fn client_for(video: Size, work: Size, scale: u32) -> Size {
    let px = |dip: f32| dip_to_px(dip, scale) as f32;
    let chrome_w = 2.0 * px(PAD_DIP);
    let chrome_h =
        px(PAD_DIP) + px(TIMELINE_GAP_DIP) + px(TIMELINE_DIP) + px(CLIP_ROW_DIP) + px(BOTTOM_DIP);
    let room_w = (work.w as f32 * SCREEN_SHARE - chrome_w).max(1.0);
    let room_h = (work.h as f32 * SCREEN_SHARE - px(TITLE_DIP) - chrome_h).max(1.0);
    let (vw, vh) = (video.w.max(1) as f32, video.h.max(1) as f32);
    let k = (room_w / vw).min(room_h / vh).min(1.0);
    Size {
        w: ((vw * k + chrome_w).round() as u32).max(px(MIN_CLIENT_DIP.0) as u32),
        h: ((vh * k + chrome_h).round() as u32).max(px(MIN_CLIENT_DIP.1) as u32),
    }
}

/// The player for the clip at `path`, decoding on the kept media device ([`media_device`]:
/// the one the recording just ended on, so a Stop makes none) and shown on `device`: a
/// fragmented clip is remuxed first
/// (`remuxing` is called as it starts), so it seeks exactly; should the remux fail, the clip
/// plays as it is. The remux stops, leaving the clip as it was and no temporary, once
/// `cancelled` says so (the window closed, or the helper ends). The caller holds a
/// [`TempWorker`] meanwhile, so the helper waits for it.
pub fn load_clip(
    path: &Path,
    device: &ID3D11Device,
    remuxing: &dyn Fn(),
    cancelled: &dyn Fn() -> bool,
) -> Result<Player, MediaError> {
    if clip_is_fragmented(path)? {
        remuxing();
        let t0 = Instant::now();
        let remuxed = remux_unless(path, REMUX_LIMIT, &|| cancelled() || temp_work_cut());
        if matches!(remuxed, Err(MediaError::Cancelled)) {
            return Err(MediaError::Cancelled);
        }
        match remuxed {
            Ok(()) => info!(
                ms = t0.elapsed().as_millis() as u64,
                "clip: a fragmented clip remuxed before playing"
            ),
            Err(e) => warn!(
                kind = e.category(),
                "clip: the remux failed, playing original"
            ),
        }
    }
    play_file(path, device)
}

/// Runs `load` with the clip `held` at its name, up to the remux at most: that puts a new
/// file in its place.
fn load_held<R>(
    held: Option<std::fs::File>,
    remuxing: &dyn Fn(),
    load: impl FnOnce(&dyn Fn()) -> R,
) -> R {
    let held = std::cell::Cell::new(held);
    load(&|| {
        drop(held.take());
        remuxing();
    })
}

type ExternalSource = std::sync::OnceLock<snip_win::transfer_file::ExternalClip>;

// Bound slow disk and network reads even when their windows close first.
static VALIDATING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
const MAX_VALIDATING: usize = 4;
struct Validation;
impl Validation {
    fn begin() -> Result<Self, &'static str> {
        VALIDATING
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < MAX_VALIDATING).then_some(n + 1)
            })
            .map(|_| Self)
            .map_err(|_| "Other videos are opening. Try again in a moment")
    }
}
impl Drop for Validation {
    fn drop(&mut self) {
        VALIDATING.fetch_sub(1, Ordering::Release);
    }
}

fn load_external<T, E>(
    guard: &ExternalSource,
    path: &Path,
    cancelled: &dyn Fn() -> bool,
    play: impl FnOnce() -> Result<T, E>,
) -> Result<T, &'static str> {
    let opened = if guard.get().is_none() {
        let _slot = Validation::begin()?;
        Some(snip_win::transfer_file::ExternalClip::open_unless(
            path, cancelled,
        )?)
    } else {
        None
    };
    if cancelled() {
        return Err("Opening cancelled");
    }
    let player = play().map_err(|_| {
        opened
            .as_ref()
            .or_else(|| guard.get())
            .map_or(OPEN_FAILED, |lock| lock.playback_error())
    })?;
    if let Some(lock) = opened {
        let _ = guard.set(lock);
    }
    Ok(player)
}

// The external path must never enter the remux branch, even on a device reset.
fn play_file(path: &Path, device: &ID3D11Device) -> Result<Player, MediaError> {
    let t0 = Instant::now();
    let media = media_device()
        .inspect_err(|e| warn!("clip: no media device ({e}); the player decodes on the window's"))
        .ok();
    let device_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let player = Player::open_isolated(path, media.as_ref().map(|m| m.device()), device);
    info!(
        device_ms,
        open_ms = t0.elapsed().as_secs_f64() * 1000.0 - device_ms,
        "clip: player open phases"
    );
    player
}

/// Where a player taken down by a graphics reset was.
#[derive(Debug, Clone, Copy)]
struct Resume {
    frame: u64,
    playing: bool,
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

/// A message showing as the window's toast.
struct ShownToast {
    since: Instant,
    kind: ToastKind,
    text: String,
    measured: (ToastText, u32),
    /// The one it took the place of, while its content cross-fades into this one's.
    replacing: Option<ReplacedToast>,
}

/// What a toast that another took the place of said, and when that was
/// ([`bar_toast_replaced`]).
struct ReplacedToast {
    kind: ToastKind,
    text: String,
    measured: (ToastText, u32),
    at: Instant,
}

/// The play mark's fade.
#[derive(Debug, Clone, Copy)]
struct Fade {
    shown: bool,
    from: f32,
    since: Instant,
}

impl Fade {
    fn at(&self, now: Instant, animate: bool) -> f32 {
        let to = if self.shown { 1.0 } else { 0.0 };
        if !animate {
            return to;
        }
        let t = now.saturating_duration_since(self.since).as_secs_f32() / MARK_FADE.as_secs_f32();
        if self.shown {
            (self.from + t).min(1.0)
        } else {
            (self.from - t).max(0.0)
        }
    }

    fn running(&self, now: Instant, animate: bool) -> bool {
        animate && self.at(now, true) != if self.shown { 1.0 } else { 0.0 }
    }
}

/// The first frame of a window shown before it (a slow open): it fades into the black
/// plate evenly over [`FAST_EASE`], at once with Windows' "Animation effects" off.
/// The usual open (the window shown with its frame) has no fade.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum FirstImage {
    /// The window showed with its frame, or the fade is over.
    #[default]
    Settled,
    /// The window shows its plate without a frame yet.
    Awaited,
    /// The frame came at this moment and fades in.
    Since(Instant),
}

impl FirstImage {
    /// The frame's opacity at `now`.
    fn opacity(self, now: Instant, animate: bool) -> f32 {
        match self {
            FirstImage::Since(t) if animate => {
                let k = now.saturating_duration_since(t).as_secs_f32() / FAST_EASE.as_secs_f32();
                k.min(1.0)
            }
            _ => 1.0,
        }
    }

    fn running(self, now: Instant, animate: bool) -> bool {
        matches!(self, FirstImage::Since(t) if animate && now.saturating_duration_since(t) < FAST_EASE)
    }
}

/// The window's frames from its showing to [`OPEN_TRACE`] later, for the log: it asks for
/// every display frame meanwhile, so a gap tells the window's thread was held up during the
/// open's motion (Windows' own and the first frame's fade).
#[derive(Debug, Default, Clone, Copy)]
struct OpenTrace {
    since: Option<Instant>,
    last: Option<Instant>,
    frames: u32,
    longest_gap: Duration,
}

impl OpenTrace {
    fn start(&mut self, now: Instant) {
        *self = OpenTrace {
            since: Some(now),
            last: Some(now),
            ..OpenTrace::default()
        };
    }

    fn due(&self) -> Option<Instant> {
        self.since.map(|s| s + OPEN_TRACE)
    }

    #[cfg(test)]
    fn running(&self) -> bool {
        self.since.is_some()
    }

    /// A frame at `now`; the summary once the traced time is over.
    fn frame(&mut self, now: Instant) -> Option<(u32, Duration)> {
        let since = self.since?;
        if let Some(l) = self.last {
            self.longest_gap = self.longest_gap.max(now.saturating_duration_since(l));
        }
        self.last = Some(now);
        self.frames += 1;
        if now.saturating_duration_since(since) < OPEN_TRACE {
            return None;
        }
        self.since = None;
        Some((self.frames, self.longest_gap))
    }
}

/// Whether a player just opened starts playing: where it was after a graphics reset, else
/// as the clip opens ([`PLAY_ON_OPEN`]) unless Play was pressed while it opened (`queued`).
fn opens_playing(resume: Option<Resume>, queued: bool) -> bool {
    resume.map_or(PLAY_ON_OPEN || queued, |r| r.playing)
}

/// Whether the stand-in (the recording's first frame, shown before the clip can play) is
/// drawn under the player's frame: until that frame is there and while it fades in at
/// opacity `first`. The player's first frame is the same picture, so the swap is unseen.
fn stand_in_shows(player_frame: bool, first: f32) -> bool {
    !player_frame || first < 1.0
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
    polling_share: bool,
    opening_trim: Option<Arc<std::fs::File>>,
    /// The clip a request asked for, held at its name until the next [`State::load`] ends.
    opening_held: Option<std::fs::File>,
    failed_save: bool,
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
    play_glyph: GlyphSwap,
    mute_glyph: GlyphSwap,
    pointer: Option<Point>,
    tracking_leave: bool,
    pressed: Option<ControlId>,
    /// Dragging along the timeline: whether it played before.
    scrubbing: Option<bool>,
    timeline_hover: bool,
    /// Eased timeline track thickness (4 <-> 6 DIP) and thumb inner radius (6 <-> 7 <-> 5 DIP).
    timeline_track: ScalarBlend,
    timeline_thumb: ScalarBlend,
    /// Hovered trim handle, and per-handle hover/press blends (`[TrimStart, TrimEnd]`).
    handle_hover: Option<ControlId>,
    handle_blends: [StateBlend; 2],
    flyout: Option<VolumeFlyout>,
    flyout_presence: SlideFlyout,
    flyout_anims: BarAnimations,
    volume_slider_hover: bool,
    volume_thumb: ScalarBlend,
    dragging_volume: bool,
    backdrop: Backdrop,
    toast: Option<ShownToast>,
    toast_backdrop: Backdrop,
    mark: Fade,
    tip: Option<Layer>,
    tip_presence: Presence,
    tip_backdrop: Backdrop,
    rest: Option<(ControlId, Instant)>,
    /// The tooltip showing (the timeline's moves with the pointer).
    tip_shown: Option<Tooltip>,
    /// The bar/row where a tooltip already showed: moving to another control inside it
    /// swaps the tooltip on the next frame without hover delay or fade flicker.
    tip_warm: Option<Rect>,
    /// Pending tooltip update coalesced to the next display frame (`tip_frame`).
    tip_dirty: bool,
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
    /// When the strip's frames were all there (they fade in from then).
    strip_since: Option<Instant>,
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
    /// that frame fades in ([`FirstImage`]).
    first_image: FirstImage,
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

impl ClipWindow {
    /// Opens a window for the clip at `path` (checked by the caller), painting with
    /// `renderer` (made on a video-capable device), its player opened on a worker; `wake`
    /// wakes the loop when a worker reports. The window shows with its first frame.
    pub fn open(renderer: Rc<Renderer>, path: PathBuf, wake: Wake) -> Result<ClipWindow, WinError> {
        Self::open_held(renderer, path, wake, None)
    }

    /// [`ClipWindow::open`] for a clip `held` at its name until its player has opened it.
    pub(crate) fn open_held(
        renderer: Rc<Renderer>,
        path: PathBuf,
        wake: Wake,
        held: Option<std::fs::File>,
    ) -> Result<ClipWindow, WinError> {
        let window = ClipWindow::make(renderer, path, wake)?;
        {
            let mut s = window.state.borrow_mut();
            s.opening_held = held;
            s.load(None);
        }
        Ok(window)
    }

    /// Only for an explicit Explorer request. Keep the source locked for
    /// reading until the last worker and the window have let it go.
    pub fn open_external(
        renderer: Rc<Renderer>,
        path: PathBuf,
        wake: Wake,
    ) -> Result<Self, WinError> {
        let window = Self::make_for(renderer, path, wake, true)?;
        window.state.borrow_mut().load(None);
        Ok(window)
    }

    /// Keep a normal recording window distinct from an Explorer view.
    pub fn external(&self) -> bool {
        self.state.borrow().external.is_some()
    }

    /// The window for a recording the user just stopped, to review once its file is closed
    /// ([`ClipWindow::finished`]): made hidden, the clip not opened yet, and brought to the
    /// foreground now. The Stop lets this process take the foreground (the click on the
    /// record bar went to it; Core hands its right on with Win+Shift+R), but only until the
    /// user's next input elsewhere, which comes long before the file is closed; a process
    /// whose window is in front keeps the right, so the window shows in front then.
    ///
    /// With `stand_in` (the recording's first frame on the renderer's device, and the time
    /// recorded in milliseconds) it shows at the loop's next frame (the record bar's leave has
    /// begun on screen by then), sized to the clip, on that frame: the clip
    /// opens paused on it, so the player's own first frame takes over unseen, fading in over
    /// it. Its controls wait until the clip can play.
    pub fn open_ahead(
        renderer: Rc<Renderer>,
        path: PathBuf,
        wake: Wake,
        stand_in: Option<(ID3D11Texture2D, u64)>,
    ) -> Result<ClipWindow, WinError> {
        let window = ClipWindow::make(renderer, path, wake)?;
        {
            let mut s = window.state.borrow_mut();
            s.ahead = true;
            s.stopped_at = Some(s.opened);
        }
        let t = snip_win::try_foreground(window.hwnd());
        info!(
            taken = t.ours,
            set = t.set,
            attach_tried = t.attach_tried,
            attached = t.attached,
            "clip: made at the Stop, hidden; the foreground"
        );
        window.state.borrow_mut().stand_in_due = stand_in;
        Ok(window)
    }

    /// The clip's file is closed: the clip opens, and the window made by
    /// [`ClipWindow::open_ahead`] shows with its first frame, as one [`ClipWindow::open`]
    /// made now.
    pub fn finished(&self) {
        let mut s = self.state.borrow_mut();
        s.ahead = false;
        s.opened = Instant::now();
        s.load(None);
    }

    /// Closes it as the user's close does (Windows' close motion); drop it afterwards.
    pub fn close(&self) {
        if let Ok(mut s) = self.state.try_borrow_mut() {
            s.close();
        }
    }

    /// Whether it has shown (a window made at the Stop may show before the clip is there).
    pub fn shown(&self) -> bool {
        self.state.try_borrow().is_ok_and(|s| s.shown)
    }

    /// The window and its state, hidden, the clip not opened yet.
    fn make(renderer: Rc<Renderer>, path: PathBuf, wake: Wake) -> Result<ClipWindow, WinError> {
        Self::make_for(renderer, path, wake, false)
    }

    fn make_for(
        renderer: Rc<Renderer>,
        path: PathBuf,
        wake: Wake,
        external: bool,
    ) -> Result<Self, WinError> {
        let opened = Instant::now();
        renderer.recover_if_lost()?;
        register_frame_class(CLASS, Some(window_proc))?;
        let (work, scale) = cursor_work_area()?;
        let client_size = Size {
            w: (work.width() as f32 * 0.6) as u32,
            h: (work.height() as f32 * 0.6) as u32,
        };
        let client = centred_client(client_size, work, scale);
        let outer = frame_outer_for(client, scale * 96 / 100);
        let title = HSTRING::from(clip_title(&path));
        // SAFETY: the class is registered; the strings live through the call. The window is
        // destroyed by `ClipWindow`'s drop.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOREDIRECTIONBITMAP | WS_EX_APPWINDOW,
                CLASS,
                &title,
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
        .map_err(|e| WinError::new("clip: CreateWindowExW", e.code().0))?;
        match State::new(hwnd, renderer, path, wake, opened, external) {
            Ok(state) => {
                let window = ClipWindow {
                    state: Box::new(RefCell::new(state)),
                };
                let ptr: *const RefCell<State> = &*window.state;
                // SAFETY: our window; the pointer stays valid until `drop` clears it, before
                // the box is freed.
                unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize) };
                Ok(window)
            }
            Err(e) => {
                // SAFETY: our window, made above, with no state pointer.
                let _ = unsafe { DestroyWindow(hwnd) };
                Err(e)
            }
        }
    }

    /// The clip shown.
    pub fn path(&self) -> PathBuf {
        self.state.borrow().path.clone()
    }

    /// The window.
    pub fn hwnd(&self) -> isize {
        self.state.borrow().hwnd.0 as isize
    }

    /// Whether the user closed it (drop it then).
    pub fn closed(&self) -> bool {
        self.state.try_borrow().is_ok_and(|s| s.closed)
    }

    /// Tell the helper when the last decoder has let go of this closed clip.
    pub(crate) fn after_decoders(&self, ready: Wake) {
        if let Ok(mut s) = self.state.try_borrow_mut() {
            s.give_back = Some(ready);
        }
    }

    /// Shows it in front (another `OpenClip` for the same file).
    pub fn bring_to_front(&self) {
        if let Ok(mut state) = self.state.try_borrow_mut()
            && state.external.is_some()
            && !state.loading
            && state.player.is_none()
            && !state.closed
        {
            state.load(None);
        }
        let hwnd = self.hwnd();
        if self.state.try_borrow().is_ok_and(|s| s.shown) {
            let _ = snip_win::bring_to_front(hwnd);
        }
    }

    /// Whether it needs the display's next frame at `now`: playing, a frame on its way,
    /// something moving, or something to repaint.
    pub fn needs_frame(&self, now: Instant) -> bool {
        self.state.try_borrow().is_ok_and(|s| s.needs_frame(now))
    }

    /// When it next needs to be looked at while still (a toast's leave, a tooltip, its
    /// showing).
    pub fn next_due(&self, now: Instant) -> Option<Instant> {
        self.state.try_borrow().ok().and_then(|s| s.next_due(now))
    }

    /// Handles what the workers reported.
    pub fn turn(&self, now: Instant) {
        let (mut job, owner) = {
            let Ok(mut s) = self.state.try_borrow_mut() else {
                return;
            };
            s.turn(now);
            let Some(job) = s.sharing.take() else { return };
            if !s.share_ready() {
                return;
            }
            s.polling_share = true;
            (job, s.hwnd.0 as isize)
        };
        // ShowShareUIForWindow can pump messages. Release the window borrow first.
        let result = job.poll(owner);
        if let Ok(mut s) = self.state.try_borrow_mut() {
            s.polling_share = false;
            if s.sharing.is_some() || !s.share_ready() {
                return;
            }
            if result.is_err() {
                s.show_toast(ToastKind::Problem, snip_win::share::FAILED);
            } else if !job.finished() {
                s.sharing = Some(job);
            }
        }
    }

    /// One frame: the player's newest frame and the motion, painted where they changed.
    pub fn frame(&self, now: Instant) {
        if let Ok(mut s) = self.state.try_borrow_mut() {
            s.frame(now);
        }
    }

    /// The counter of the test pattern on the frame shown (a test hook).
    #[doc(hidden)]
    pub fn shown_counter(&self) -> Option<u64> {
        let s = self.state.try_borrow().ok()?;
        let t = s.shown_texture.as_ref()?;
        snip_media::texture_counter(&s.renderer.device(), t)
    }

    /// Whether the clip plays (a test hook).
    #[doc(hidden)]
    pub fn is_playing(&self) -> bool {
        self.state
            .try_borrow()
            .is_ok_and(|s| s.player.as_ref().is_some_and(Player::is_playing))
    }

    /// Whether the sound is off (a test hook).
    #[doc(hidden)]
    pub fn is_muted(&self) -> bool {
        self.state.try_borrow().is_ok_and(|s| s.muted)
    }

    /// The frame shown or sought (a test hook).
    #[doc(hidden)]
    pub fn position_frame(&self) -> u64 {
        self.state.try_borrow().map_or(0, |s| s.position)
    }

    /// Whether trim mode is on (a test hook).
    #[doc(hidden)]
    pub fn is_trimming(&self) -> bool {
        self.state.try_borrow().is_ok_and(|s| s.trim.is_some())
    }

    /// Whether the GIF panel is open (a test hook).
    #[doc(hidden)]
    pub fn gif_panel_open(&self) -> bool {
        self.state.try_borrow().is_ok_and(|s| s.gif_open())
    }

    /// The toast's text showing, if any (a test hook).
    #[doc(hidden)]
    pub fn toast_text(&self) -> Option<String> {
        let s = self.state.try_borrow().ok()?;
        s.toast.as_ref().map(|t| t.text.clone())
    }

    /// Presses GIF panel control `id` as a click would (a test hook).
    #[doc(hidden)]
    pub fn press_gif(&self, id: ControlId) {
        if let Ok(mut s) = self.state.try_borrow_mut() {
            s.gif_act(id, Instant::now());
        }
    }

    /// The Save dialog, the clipboard and Copy's folder the GIF panel uses (a test hook:
    /// tests never touch the real ones unless they mean to).
    #[doc(hidden)]
    pub fn set_gif_seams(&self, seams: GifSeams) {
        if let Ok(mut s) = self.state.try_borrow_mut() {
            s.gif.seams = seams;
        }
    }

    /// Where to press on trim handle `id` and where to let go so it lands on frame `to`,
    /// client pixels (a test hook).
    #[doc(hidden)]
    pub fn trim_drag_points(&self, id: ControlId, to: u64) -> Option<(Point, Point)> {
        let s = self.state.try_borrow().ok()?;
        let (start, end) = s.timeline.handles(s.scale)?;
        let (k0, k1) = s.timeline.trim?;
        let (r, edge) = if id == ControlId::TrimStart {
            (start, k0)
        } else {
            (end, k1)
        };
        let at = timeline_bar(s.layout.timeline, s.frames.max(1), to, None).playhead_x;
        let from = Point {
            x: (r.left + r.right) / 2,
            y: (r.top + r.bottom) / 2,
        };
        Some((
            from,
            Point {
                x: from.x + at - edge,
                y: from.y,
            },
        ))
    }
}

impl Drop for ClipWindow {
    fn drop(&mut self) {
        let hwnd = self.state.borrow().hwnd;
        // SAFETY: our window, on its own thread; the state pointer is cleared first so no
        // message reaches the state while it is freed.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(hwnd);
        }
        let mut s = self.state.borrow_mut();
        s.stop_strip();
        // The player's drop waits for its thread: not on this one.
        if s.player.is_some() || s.strip_job.is_some() {
            let closing = Closing {
                player: s.player.take(),
                strip: s.strip_job.take(),
                give_back: s.give_back.take(),
            };
            drop_elsewhere("facet-clip-close", closing);
        }
        s.closing.store(true, Ordering::SeqCst);
        // A trim still running stops, leaving no file; so does a GIF's export.
        if let Some(j) = &s.trim_job {
            j.cancel.store(true, Ordering::Relaxed);
        }
        if let Some(g) = s.gif.panel.as_mut() {
            g.stop_estimate();
            g.cancel_work();
        }
        s.tip = None;
    }
}

/// The work area and scale of the monitor under the pointer.
fn cursor_work_area() -> Result<(Rect, u32), WinError> {
    let mut p = POINT::default();
    // SAFETY: `p` is a live local.
    let _ = unsafe { GetCursorPos(&mut p) };
    work_area_for(Rect {
        left: p.x,
        top: p.y,
        right: p.x + 1,
        bottom: p.y + 1,
    })
}

/// A client area of `size` centred in `work` under a title bar at `scale`.
fn centred_client(size: Size, work: Rect, scale: u32) -> Rect {
    let title = dip_to_px(TITLE_DIP, scale);
    let (w, h) = (size.w as i32, size.h as i32);
    let left = work.left + (work.width() as i32 - w) / 2;
    let top = work.top + (work.height() as i32 - h - title) / 2 + title;
    Rect {
        left,
        top: top.max(work.top + title),
        right: left + w,
        bottom: top.max(work.top + title) + h,
    }
}

fn client_point(lp: LPARAM) -> Point {
    Point {
        x: i32::from((lp.0 & 0xffff) as u16 as i16),
        y: i32::from(((lp.0 >> 16) & 0xffff) as u16 as i16),
    }
}

fn grow(r: Rect, by: i32) -> Rect {
    Rect {
        left: r.left - by,
        top: r.top - by,
        right: r.right + by,
        bottom: r.bottom + by,
    }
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
            volume: START_VOLUME,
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
            polling_share: false,
            opening_trim: None,
            opening_held: None,
            failed_save: false,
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
            play_glyph: GlyphSwap::new(PLAY_ICON),
            mute_glyph: GlyphSwap::new(VOLUME_ICON),
            pointer: None,
            tracking_leave: false,
            pressed: None,
            scrubbing: None,
            timeline_hover: false,
            timeline_track: ScalarBlend::new(4.0, STATE_BLEND),
            timeline_thumb: ScalarBlend::new(6.0, STATE_BLEND),
            handle_hover: None,
            handle_blends: [StateBlend::new(ControlState::Normal); 2],
            flyout: None,
            flyout_presence: SlideFlyout::new(animate),
            flyout_anims: BarAnimations::new(animate),
            volume_slider_hover: false,
            volume_thumb: ScalarBlend::new(6.0, STATE_BLEND),
            dragging_volume: false,
            backdrop: Backdrop::new(0.0),
            toast: None,
            toast_backdrop: Backdrop::new(0.0),
            mark: Fade {
                shown: false,
                from: 0.0,
                since: opened,
            },
            tip: None,
            tip_presence: Presence::new(TIP, animate),
            tip_backdrop: Backdrop::new(0.0),
            rest: None,
            tip_shown: None,
            tip_warm: None,
            tip_dirty: false,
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
            strip_since: None,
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
            first_image: FirstImage::default(),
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
        Rect {
            left: 0,
            top: 0,
            right: self.client.w as i32,
            bottom: self.client.h as i32,
        }
    }

    // ---------- The player ----------

    /// Shows the window at once on the recording's first frame `texture`, sized to it, the
    /// clip's length `duration_ms` as recorded, its controls waiting for the clip.
    fn show_stand_in(&mut self, texture: &ID3D11Texture2D, duration_ms: u64) {
        let image = match self.renderer.texture_image(texture) {
            Ok(i) => i,
            Err(e) => {
                warn!("clip: no stand-in frame ({e}); it shows with the clip");
                return;
            }
        };
        self.video = image.size();
        self.stand_in = Some(image);
        self.not_ready = true;
        self.duration_ms = duration_ms;
        self.bar_state.duration_ms = duration_ms;
        self.fit_window_to_video();
        self.relayout();
        self.show_window();
    }

    /// Opens the player on a worker (again after a graphics reset, at `resume`).
    fn load(&mut self, resume: Option<Resume>) {
        self.loading = true;
        self.awaiting = true;
        self.sharing = None;
        let external = self.external.clone();
        let trim = self.opening_trim.clone();
        let held = self.opening_held.take();
        if external.is_some() {
            self.set_busy(Some("Opening video…".to_owned()), Instant::now());
            self.relayout_bar();
        }
        let generation = self.renderer.generation();
        let (path, device, tx, wake, closing) = (
            self.path.clone(),
            self.renderer.device(),
            self.tx.clone(),
            self.wake.clone(),
            Arc::clone(&self.closing),
        );
        // Counted from here (a fragmented clip is remuxed in place), so the helper does not
        // end before the worker has removed its temporary.
        let worker = TempWorker::new();
        let spawned = std::thread::Builder::new()
            .name("facet-clip-open".into())
            .spawn(move || {
                let started = Instant::now();
                let _trim = trim;
                let remuxing = || {
                    let _ = tx.send(Done::Remuxing);
                    wake();
                };
                let cancelled = || closing.load(Ordering::SeqCst);
                let r = if let Some(guard) = external {
                    load_external(&guard, &path, &cancelled, || play_file(&path, &device))
                        .map_err(str::to_owned)
                } else {
                    load_held(held, &remuxing, |remuxing| {
                        load_clip(&path, &device, remuxing, &cancelled).map_err(|e| e.to_string())
                    })
                };
                drop(worker);
                info!(
                    ms = started.elapsed().as_millis() as u64,
                    ok = r.is_ok(),
                    "clip: player opened"
                );
                let _ = tx.send(Done::Loaded(r, resume, generation));
                wake();
            });
        if let Err(e) = spawned {
            warn!("clip: no thread to open the clip: {e}");
            self.loaded(Err(e.to_string()), None, generation, Instant::now());
        }
    }

    fn loaded(
        &mut self,
        r: Result<Player, String>,
        resume: Option<Resume>,
        generation: u64,
        now: Instant,
    ) {
        if r.is_ok() && generation != self.renderer.generation() {
            // A graphics reset while it opened: its frames are on the lost device. Opened
            // again on the new one, where it was meant to start.
            info!("clip: the player opened on a lost device; it opens again");
            if let Ok(p) = r {
                drop_elsewhere("facet-clip-close", p);
            }
            self.load(resume);
            return;
        }
        self.loading = false;
        self.opening_trim = None;
        self.not_ready = false;
        self.set_busy(None, now);
        match r {
            Ok(mut p) => {
                p.set_volume(self.volume);
                p.set_muted(self.muted);
                if let Some(t) = self.trim {
                    p.set_loop_range(Some(t.range));
                }
                self.frames = p.frames();
                self.video = p.size();
                self.duration_ms =
                    u64::try_from(p.duration() / (TICKS_PER_SECOND / 1000)).unwrap_or(0);
                self.bar_state.duration_ms = self.duration_ms;
                if let Some(r) = resume {
                    p.seek_frame(r.frame);
                    self.position = r.frame;
                }
                if opens_playing(resume, self.play_queued) {
                    p.play();
                } else if resume.is_none() {
                    // Paused on the first frame: the play mark shows with it. In a window
                    // already showing (a trimmed clip opened in its place) it fades in; on
                    // a cold open it is there with the first frame, as the window is.
                    if self.shown {
                        self.set_mark(true, now);
                    } else {
                        self.mark = Fade {
                            shown: true,
                            from: 1.0,
                            since: now,
                        };
                    }
                }
                p.set_wake(Arc::clone(&self.wake));
                self.play_queued = false;
                self.playing = p.is_playing();
                self.play_glyph
                    .snap(if self.playing { PAUSE_ICON } else { PLAY_ICON });
                self.player = Some(p);
                if !self.shown {
                    self.fit_window_to_video();
                }
            }
            Err(reason) => {
                if self.external.is_some() {
                    self.external = Some(Arc::default());
                }
                warn!("clip: cannot open");
                if self.play_queued {
                    self.play_queued = false;
                    self.play_glyph.set(PLAY_ICON, now, self.animate);
                }
                self.awaiting = false;
                let line = if self.external.is_some() {
                    reason.as_str()
                } else {
                    OPEN_FAILED
                };
                self.show_toast(ToastKind::Problem, line);
                self.show_window();
            }
        }
        self.relayout();
        self.gif_finish_load(now);
    }

    /// Before it first shows: the window sized to the video on the monitor it is on.
    fn fit_window_to_video(&mut self) {
        let Ok((work, scale)) = cursor_work_area() else {
            return;
        };
        let size = client_for(self.video, work.size(), scale);
        let client = centred_client(size, work, scale);
        let outer = frame_outer_for(client, scale * 96 / 100);
        // SAFETY: our window, on its thread. The WM_SIZE it sends finds the state borrowed
        // and goes to the default handling; the size is read again below.
        let _ = unsafe {
            SetWindowPos(
                self.hwnd,
                None,
                outer.left,
                outer.top,
                outer.right - outer.left,
                outer.bottom - outer.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
        };
        self.scale = frame_scale(self.hwnd.0 as isize);
        self.resized();
    }

    fn show_window(&mut self) {
        if self.shown {
            return;
        }
        self.shown = true;
        self.whole = true;
        if self.shown_image.is_none() {
            self.first_image = FirstImage::Awaited;
        }
        self.paint(Instant::now());
        if let Err(e) = snip_win::taskbar::identify(self.hwnd.0 as isize) {
            warn!("clip: cannot group taskbar button: {e}");
        }
        // SAFETY: our window, on its thread.
        let _ = unsafe { ShowWindow(self.hwnd, SW_SHOWNORMAL) };
        // As the editor: a show whose activation Windows refuses (opened from the
        // notification centre) leaves the window behind; it is raised in the same call.
        let shown = snip_win::front::bring_shown(self.hwnd.0 as isize);
        let t = shown.front;
        if let Some(r) = &shown.raise {
            if r.raised && r.covered_after.is_empty() {
                info!(covered_before = ?r.covered_before, before = shown.before, "clip: the show left it behind; raised to the top at once");
            } else {
                warn!(raised = r.raised, covered_before = ?r.covered_before, covered_after = ?r.covered_after, before = shown.before, "clip: the show left it behind and the raise did not put it on top");
            }
        }
        self.open_trace.start(Instant::now());
        info!(
            ms = self.opened.elapsed().as_millis() as u64,
            since_stop_ms = self.stopped_at.map(|t| t.elapsed().as_millis() as u64),
            frame = self.shown_image.is_some(),
            stand_in = self.stand_in.is_some(),
            foreground = t.ours,
            set = t.set,
            attach_tried = t.attach_tried,
            attached = t.attached,
            "clip: window shown"
        );
    }

    /// Takes the player's newest frame at `now`, if any: the plate repaints.
    fn take_frame(&mut self, now: Instant) {
        let Some(p) = self.player.as_mut() else {
            return;
        };
        let Some(texture) = p.frame() else {
            return;
        };
        let texture = texture.clone();
        let p_shown = p.frame_shown();
        let provisional = p.frame_is_provisional();
        let key = texture.as_raw() as usize;
        if !self.images.iter().any(|(k, _)| *k == key) {
            match self.renderer.texture_image(&texture) {
                Ok(i) => {
                    self.images.push((key, i));
                    // A clip opened again (the trimmed copy) leaves the old one's frame:
                    // dropped once the new player's are all there.
                    if self.images.len() > PLAYER_TEXTURES {
                        self.images.remove(0);
                    }
                }
                Err(e) => {
                    warn!("clip: cannot show a frame: {e}");
                    return;
                }
            }
        }
        self.shown_image = Some(key);
        self.shown_texture = Some(texture);
        if self.first_image == FirstImage::Awaited {
            self.first_image = FirstImage::Since(now);
        }
        // A provisional picture (the seek's frame has not ticked yet; it may still be the frame
        // before) shows, but the window still waits for the real frame and never takes it as
        // the frame sought. Otherwise taken from the player only now that its image exists: a
        // frame that failed to show is never the one a step goes from.
        if provisional {
            self.parts.push(self.layout.plate);
            return;
        }
        self.shown_frame = p_shown;
        self.awaiting = false;
        self.parts.push(self.layout.plate);
        // Paused: the playhead stays on the picture, also when a frame made before the pause
        // comes after it.
        if !self.playing && self.scrubbing.is_none() && !self.dragging_handle() {
            self.sync_paused_playhead();
        }
        if !self.first_frame_logged {
            self.first_frame_logged = true;
            info!(
                ms = self.opened.elapsed().as_millis() as u64,
                since_stop_ms = self.stopped_at.map(|t| t.elapsed().as_millis() as u64),
                "clip: first frame, playable"
            );
        }
    }

    /// Follows the player: playing or not, where the playhead is.
    fn follow_player(&mut self, now: Instant) {
        let Some(p) = self.player.as_ref() else {
            return;
        };
        let snap = p.snapshot();
        if let Some(e) = &snap.error
            && self.playing
        {
            warn!("clip: playback stopped: {e}");
            if self.external.is_some() {
                self.show_toast(
                    ToastKind::Problem,
                    "Can’t play the video. Check the drive or network connection",
                );
            }
        }
        let (playing, f) = (snap.playing, snap.position_frame);
        if self.scrubbing.is_none() && !self.dragging_handle() && playing != self.playing {
            // Only the player's end (or a failure) stops it: the window's own pauses set
            // `self.playing` as they pause.
            let ended = self.playing && snap.error.is_none();
            self.playing = playing;
            self.play_glyph.set(
                if playing { PAUSE_ICON } else { PLAY_ICON },
                now,
                self.animate,
            );
            self.set_mark(!playing, now);
            self.relayout_bar();
            if ended {
                // Played to its end: the playhead and the picture on the last frame.
                self.seek(self.frames.saturating_sub(1));
                return;
            }
        }
        if playing && !self.awaiting && f != self.position {
            self.move_playhead(f);
        }
    }

    /// The playhead on `frame`: the timeline where it moved, the time where it reads
    /// differently.
    fn move_playhead(&mut self, frame: u64) {
        self.position = frame;
        let t = self.timeline_at(frame);
        if t != self.timeline {
            self.parts.push(self.timeline_area());
        }
        self.timeline = t;
        let ms = self.ms_of(frame);
        let before = self.bar_state.position_ms;
        self.bar_state.position_ms = ms;
        // Trim mode reads to the millisecond, else to the second.
        let differs = if self.trim.is_some() {
            ms != before
        } else {
            ms / 1000 != before / 1000
        };
        if differs {
            self.parts.push(self.time_area());
        }
    }

    fn fps(&self) -> u8 {
        self.player.as_ref().map_or(30, Player::fps)
    }

    /// When frame `frame` starts: to the nearest millisecond in trim mode (as its
    /// readouts), else to the millisecond before (the time counts whole seconds).
    fn ms_of(&self, frame: u64) -> u64 {
        if self.trim.is_some() {
            return exact_ms(frame, self.fps()).min(self.duration_ms);
        }
        let ticks = time_of(frame, self.fps());
        u64::try_from(ticks / (TICKS_PER_SECOND / 1000))
            .unwrap_or(0)
            .min(self.duration_ms)
    }

    /// The timeline with its playhead on `frame` (and in trim mode the kept part).
    fn timeline_at(&self, frame: u64) -> TimelineBar {
        let kept = self.trim.map(|t| (t.range.first, t.range.last));
        timeline_bar(self.layout.timeline, self.frames.max(1), frame, kept)
    }

    /// The frames the playhead keeps to: the kept part in trim mode, else the clip.
    fn span(&self) -> (u64, u64) {
        match self.trim {
            Some(t) => (t.range.first, t.range.last),
            None => (0, self.frames.saturating_sub(1)),
        }
    }

    fn seek(&mut self, frame: u64) {
        let last = self.frames.saturating_sub(1);
        let frame = frame.min(last);
        if let Some(p) = self.player.as_mut() {
            p.seek_frame(frame);
            self.awaiting = true;
        }
        self.move_playhead(frame);
    }

    /// The paused playhead on the frame on screen (see [`paused_playhead`]).
    fn sync_paused_playhead(&mut self) {
        let shown = self.shown_frame;
        let frame = paused_playhead(self.position, shown, self.awaiting);
        if frame != self.position {
            self.move_playhead(frame);
        }
    }

    fn play_pause(&mut self, now: Instant) {
        let (first, last) = self.span();
        let Some(p) = self.player.as_mut() else {
            // Before the clip can play: the press is kept (a second one takes it back), and
            // the button turns at once as it does when playback starts.
            if self.not_ready || self.loading {
                self.play_queued = !self.play_queued;
                let glyph = if self.play_queued {
                    PAUSE_ICON
                } else {
                    PLAY_ICON
                };
                self.play_glyph.set(glyph, now, self.animate);
                self.relayout_bar();
            }
            return;
        };
        if p.is_playing() {
            p.pause();
            self.playing = false;
            self.sync_paused_playhead();
        } else {
            if self.position >= last {
                // At the end (of the kept part): from the start again.
                p.seek_frame(first);
                self.awaiting = true;
                self.move_playhead(first);
            }
            if let Some(p) = self.player.as_mut() {
                p.play();
            }
        }
        self.playing = self.player.as_ref().is_some_and(Player::is_playing);
        self.play_glyph.set(
            if self.playing { PAUSE_ICON } else { PLAY_ICON },
            now,
            self.animate,
        );
        self.set_mark(!self.playing, now);
        self.relayout_bar();
    }

    fn step(&mut self, by: i64, now: Instant) {
        if self.player.is_none() {
            return;
        }
        if self.playing {
            if let Some(p) = self.player.as_mut() {
                p.pause();
            }
            self.playing = false;
            self.play_glyph.set(PLAY_ICON, now, self.animate);
            self.sync_paused_playhead();
            self.set_mark(true, now);
            self.relayout_bar();
        }
        let shown = self.shown_frame;
        if let Some(to) = step_target(self.position, shown, self.awaiting, by, self.span()) {
            self.seek(to);
        }
    }

    fn set_muted(&mut self, muted: bool, now: Instant) {
        self.muted = muted;
        self.mute_glyph.set(
            if muted { MUTE_ICON } else { VOLUME_ICON },
            now,
            self.animate,
        );
        if let Some(p) = self.player.as_mut() {
            p.set_muted(muted);
        }
        self.bar_state.muted = muted;
        self.relayout_bar();
        self.relayout_flyout();
    }

    fn set_volume(&mut self, volume: f32, now: Instant) {
        self.volume = volume.clamp(0.0, 1.0);
        if let Some(p) = self.player.as_mut() {
            p.set_volume(self.volume);
        }
        self.bar_state.volume = self.volume;
        if self.muted && self.volume > 0.0 {
            self.set_muted(false, now);
        }
        self.relayout_flyout();
    }

    /// Updates the bar's busy text ("Trimming N%", "Preparing…") and starts its 167 ms
    /// linear cross-fade (`TIP`) when entering or leaving busy state.
    pub(super) fn set_busy(&mut self, busy: Option<String>, now: Instant) {
        let was = self.bar_state.busy.take();
        match (&was, &busy) {
            (None, Some(_)) => {
                self.busy_ghost = None;
                self.busy_presence.set(true, now);
            }
            (Some(old), None) => {
                self.busy_ghost = Some(old.clone());
                self.busy_presence.set(false, now);
            }
            _ => {}
        }
        self.bar_state.busy = busy;
        if was != self.bar_state.busy {
            self.parts.push(self.time_area());
        }
    }

    /// Feeds the current bar and bar state into `bar_swap` (`BLEND` cross-fade on trim toggle).
    pub(super) fn sync_bar_swap(&mut self, now: Instant) {
        feed_bar_swap(
            &mut self.bar_swap,
            &mut self.bar_fed,
            &self.bar,
            &self.bar_state,
            now,
        );
    }

    /// Updates timeline track thickness, thumb dot radius and trim handle hover/press blends.
    pub(super) fn sync_timeline_motion(&mut self, now: Instant) {
        let active = self.timeline_hover || self.scrubbing.is_some();
        let track_target = if active { 6.0 } else { 4.0 };
        let thumb_target = if self.scrubbing.is_some() {
            5.0
        } else if self.timeline_hover {
            7.0
        } else {
            6.0
        };
        let mut dirty = self.timeline_track.set(track_target, now, self.animate);
        dirty |= self.timeline_thumb.set(thumb_target, now, self.animate);
        let drag_id = self.trim.and_then(|t| t.drag.map(|d| d.id));
        let locked = self.trim_running();
        for (i, id) in [ControlId::TrimStart, ControlId::TrimEnd]
            .into_iter()
            .enumerate()
        {
            let state = if drag_id == Some(id) {
                ControlState::Pressed
            } else if self.handle_hover == Some(id) && !locked {
                ControlState::Hovered
            } else {
                ControlState::Normal
            };
            dirty |= self.handle_blends[i].set(state, now, self.animate);
        }
        if dirty {
            self.parts.push(self.timeline_area());
        }
    }

    fn on_volume_slider(f: &VolumeFlyout, p: Point, scale: u32) -> bool {
        f.slider.thumb.contains(p) || grow(f.slider.track, dip_to_px(8.0, scale)).contains(p)
    }

    fn sync_volume_thumb(&mut self, now: Instant) {
        let target = if self.dragging_volume {
            5.0
        } else if self.volume_slider_hover {
            7.0
        } else {
            6.0
        };
        if self.volume_thumb.set(target, now, self.animate)
            && let Some(r) = self.flyout_area()
        {
            self.parts.push(r);
        }
    }

    fn set_mark(&mut self, shown: bool, now: Instant) {
        if shown == self.mark.shown {
            return;
        }
        let from = self.mark.at(now, self.animate);
        self.mark = Fade {
            shown,
            from,
            since: now,
        };
        self.parts.push(self.mark_area());
    }

    // ---------- Layout ----------

    fn timeline_area(&self) -> Rect {
        if self.trim.is_some() || self.layout_k > 0.0 {
            // The strip, its handles (and their focus rings), its readouts, its playhead.
            let t = self.layout.timeline;
            let side = self.px(HANDLE_DIP + 2.0);
            return Rect {
                left: t.left - side,
                top: t.top - self.px(READOUT_ROOM_DIP),
                right: t.right + side,
                bottom: t.bottom + self.px(STRIP_BELOW_DIP),
            };
        }
        let reach = self.px(TRACK_INSET_DIP + 2.0);
        Rect {
            left: self.layout.timeline.left - reach,
            top: self.layout.timeline.top,
            right: self.layout.timeline.right + reach,
            bottom: self.layout.timeline.bottom,
        }
    }

    fn time_area(&self) -> Rect {
        grow(self.layout.bar, self.px(2.0))
    }

    fn mark_area(&self) -> Rect {
        let c = self.mark_centre();
        let r = self.px(MARK_DIP / 2.0) + 2;
        Rect {
            left: c.x as i32 - r,
            top: c.y as i32 - r,
            right: c.x as i32 + r,
            bottom: c.y as i32 + r,
        }
    }

    fn mark_centre(&self) -> PointF {
        let v = fit_video(self.layout.plate, self.video);
        PointF {
            x: (v.left + v.right) as f32 / 2.0,
            y: (v.top + v.bottom) as f32 / 2.0,
        }
    }

    fn flyout_area(&self) -> Option<Rect> {
        self.flyout
            .as_ref()
            .map(|f| grow(f.bar.rect, self.px(SHADOW_DIP)))
    }

    /// Everything placed again (a new size, scale or clip).
    fn relayout(&mut self) {
        self.layout = clip_layout_for(self.client, self.scale, self.layout_k);
        self.timeline = self.timeline_at(self.position);
        self.bar_state.position_ms = self.ms_of(self.position);
        self.relayout_bar();
        self.relayout_flyout();
        self.relayout_gif();
        self.relayout_delete_ask();
        self.whole = true;
    }

    /// One frame of the trim layout transition (`layout_k` moving): `layout.bar` never moves,
    /// so skip rebuilding the clip bar.
    fn relayout_trim_step(&mut self) {
        self.layout = clip_layout_for(self.client, self.scale, self.layout_k);
        self.timeline = self.timeline_at(self.position);
        if self.gif.panel.is_some() {
            self.relayout_gif();
        }
        self.whole = true;
    }

    /// The clip bar placed again for its state, its buttons' looks kept.
    fn relayout_bar(&mut self) {
        self.bar_state.playing = self.playing || self.play_queued;
        self.bar_state.muted = self.muted;
        let mut bar =
            clip_bar(self.layout.bar, self.scale, &self.bar_state).with_states_of(&self.bar);
        hold_while_preparing(&mut bar, self.preparing());
        hold_delete(&mut bar, self.delete_disabled());
        file_actions(
            &mut bar,
            self.external.is_some(),
            self.player.is_some(),
            self.share_ready(),
        );
        if self.trim.is_some() && too_short_to_trim(self.frames, self.fps()) {
            hold_apply(&mut bar, true);
        }
        bar.hover(self.pointer.filter(|_| !self.flyout_open()));
        if let Some(id) = self.pressed
            && let Some(c) = bar.controls.iter_mut().find(|c| c.id == id)
        {
            c.state = ControlState::Pressed;
        }
        self.bar = bar;
        self.parts.push(self.time_area());
    }

    fn relayout_flyout(&mut self) {
        if self.flyout.is_none() {
            return;
        }
        let Some(button) = self.control_rect(ControlId::ClipVolume) else {
            return;
        };
        if let Some(r) = self.flyout_area() {
            self.parts.push(r);
        }
        let mut f = volume_flyout(button, self.scale, self.volume, self.muted);
        if let Some(old) = &self.flyout {
            f.bar = f.bar.with_states_of(&old.bar);
        }
        f.bar.hover(self.pointer);
        self.flyout = Some(f);
        if let Some(r) = self.flyout_area() {
            self.parts.push(r);
        }
    }

    /// Whether the volume flyout is open (not closing).
    fn flyout_open(&self) -> bool {
        self.flyout.is_some() && self.flyout_presence.shown()
    }

    fn control_rect(&self, id: ControlId) -> Option<Rect> {
        self.bar
            .controls
            .iter()
            .find(|c| c.id == id)
            .map(|c| c.rect)
    }

    fn resized(&mut self) {
        let size = frame_client_size(self.hwnd.0 as isize);
        if size.w == 0 || size.h == 0 || size == self.client {
            return;
        }
        self.client = size;
        if let Some(t) = self.target.as_mut()
            && let Err(e) = t.resize(size)
        {
            warn!("clip: cannot resize the swap chain: {e}");
        }
        self.relayout();
        self.backdrop = Backdrop::new(0.0);
        self.toast_backdrop = Backdrop::new(0.0);
        self.gif.new_backdrops();
        self.delete_ask.new_backdrop();
        if self.shown {
            // Painted at once, so a drag of the window's edge shows each size.
            self.paint(Instant::now());
        }
    }

    fn rescaled(&mut self) {
        self.scale = frame_scale(self.hwnd.0 as isize);
        self.client = Size { w: 0, h: 0 };
        self.resized();
        if let Some(t) = &mut self.toast {
            t.measured = measured(&self.renderer, &t.text, self.scale);
            t.replacing = None;
        }
        self.tip = None;
    }

    /// Windows' "Animation effects" is `on` (read again when a setting changed): turned
    /// off, everything that moves is where it was going at once and nothing asks for
    /// frames; turned on, nothing replays.
    fn animations_changed(&mut self, on: bool) {
        if on == self.animate {
            return;
        }
        self.animate = on;
        if !on {
            self.mark.from = self.mark.at(Instant::now(), false);
            if matches!(self.first_image, FirstImage::Since(_)) {
                self.first_image = FirstImage::Settled;
            }
            for handle in &mut self.handle_blends {
                handle.snap(handle.state());
            }
        }
        self.anims.set_enabled(on);
        self.bar_swap.set_enabled(on);
        self.busy_presence.set_enabled(on);
        self.flyout_presence.set_enabled(on);
        self.flyout_anims.set_enabled(on);
        self.tip_presence.set_enabled(on);
        self.trim_presence.set_enabled(on);
        self.gif.set_enabled(on);
        self.delete_ask.set_enabled(on);
        self.whole = true;
    }

    fn theme_changed(&mut self) {
        self.dark = snip_win::is_dark_mode();
        self.accent = snip_render::contrast::accent_for_theme(self.dark);
        self.mica = mica_or_solid(self.hwnd.0 as isize, self.dark);
        self.backdrop = Backdrop::new(0.0);
        self.toast_backdrop = Backdrop::new(0.0);
        self.tip_backdrop = Backdrop::new(0.0);
        self.gif.new_backdrops();
        self.delete_ask.new_backdrop();
        self.tip = None;
        self.whole = true;
    }

    // ---------- Messages ----------

    fn handle(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        let now = Instant::now();
        match msg {
            WM_ERASEBKGND => Some(LRESULT(1)),
            WM_PAINT => {
                // SAFETY: our window; the content is DirectComposition's.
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
                    self.animations_changed(snip_win::animations_enabled());
                }
                let contrast = snip_render::contrast::heard(msg, &mut self.contrast_seen);
                if contrast || snip_win::is_theme_change(msg, lp.0) {
                    self.theme_changed();
                }
                None
            }
            WM_MOUSEMOVE => {
                self.mouse_move(client_point(lp), now);
                Some(LRESULT(0))
            }
            WM_MOUSELEAVE => {
                self.tracking_leave = false;
                self.pointer = None;
                if self.bar.hover(None) {
                    self.parts.push(self.time_area());
                }
                if let Some(f) = self.flyout.as_mut()
                    && f.bar.hover(None)
                    && let Some(r) = self.flyout_area()
                {
                    self.parts.push(r);
                }
                if self.volume_slider_hover {
                    self.volume_slider_hover = false;
                    self.sync_volume_thumb(now);
                }
                if self.timeline_hover || self.handle_hover.is_some() {
                    self.timeline_hover = false;
                    self.handle_hover = None;
                    self.sync_timeline_motion(now);
                    self.parts.push(self.timeline_area());
                }
                self.gif_mouse_left(now);
                self.delete_ask_mouse_left();
                self.rest_on(None, now);
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN => {
                self.left_down(client_point(lp), now);
                Some(LRESULT(0))
            }
            WM_LBUTTONUP => {
                self.left_up(client_point(lp), now);
                Some(LRESULT(0))
            }
            WM_CAPTURECHANGED => {
                if lp.0 != self.hwnd.0 as isize {
                    self.end_drags(now);
                }
                Some(LRESULT(0))
            }
            WM_KEYDOWN => {
                let vk = (wp.0 & 0xffff) as u16;
                // Bit 30: the key was already down (Windows' auto-repeat).
                let repeat = lp.0 & (1 << 30) != 0;
                // SAFETY: plain calls.
                let (ctrl, shift) = unsafe {
                    (
                        GetKeyState(i32::from(VK_CONTROL.0)) < 0,
                        GetKeyState(i32::from(VK_SHIFT.0)) < 0,
                    )
                };
                self.key(vk, ctrl, shift, repeat, now).then_some(LRESULT(0))
            }
            WM_CLOSE => {
                self.close();
                Some(LRESULT(0))
            }
            _ => None,
        }
    }

    fn close(&mut self) {
        self.closed = true;
        self.sharing = None;
        self.gif.cancel_queued();
        self.closing.store(true, Ordering::SeqCst);
        // SAFETY: our window: hidden at once, destroyed when the loop drops it.
        let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
        self.tip = None;
        if let Some(p) = self.player.as_mut() {
            p.pause();
        }
        if self.gif.panel.is_some() {
            snip_media::release_gif_device();
        }
    }

    /// A key: Esc closes the volume flyout; Tab and Shift+Tab move the keyboard focus;
    /// Enter and Space press the focused button; the rest is [`clip_key`]'s. False when it
    /// is not the window's.
    fn key(&mut self, vk: u16, ctrl: bool, shift: bool, repeat: bool, now: Instant) -> bool {
        if let Some(taken) = self.delete_ask_key(vk, ctrl, shift, repeat, now) {
            return taken;
        }
        if let Some(taken) = self.gif_key(vk, ctrl, shift, repeat, now) {
            return taken;
        }
        if vk == VK_ESCAPE.0 && self.flyout_open() {
            self.close_flyout(now);
            return true;
        }
        if vk == VK_ESCAPE.0 && !ctrl && !repeat && self.gif.cancel_queued() {
            return true;
        }
        if vk == VK_TAB.0 && !ctrl {
            self.rest_on(None, now);
            self.move_focus(shift);
            return true;
        }
        if (vk == VK_RETURN.0 || vk == VK_SPACE.0)
            && !ctrl
            && let Some(a) = self.focus.and_then(action_of)
        {
            if !repeat {
                self.rest_on(None, now);
                self.act(a, now, true);
            }
            return true;
        }
        if let Some(a) = trim_key(vk, ctrl, self.trim.is_some(), repeat) {
            self.rest_on(None, now);
            self.act(a, now, true);
            return true;
        }
        // Left and Right move a focused trim handle one frame.
        if (vk == VK_LEFT.0 || vk == VK_RIGHT.0)
            && !ctrl
            && let Some(id) = self.focus.filter(|f| is_handle(*f))
        {
            self.rest_on(None, now);
            self.nudge_handle(id, if vk == VK_LEFT.0 { -1 } else { 1 });
            return true;
        }
        match clip_key(vk, ctrl, repeat) {
            Some(a) => {
                self.rest_on(None, now);
                self.act(a, now, true);
                true
            }
            None => false,
        }
    }

    /// Tab (Shift+Tab, `backwards`): the focus to the next control, inside the volume
    /// flyout while it is open.
    fn move_focus(&mut self, backwards: bool) {
        let next = match self.flyout.as_ref().filter(|_| self.flyout_open()) {
            Some(f) => Some(f.bar.next_focus(self.focus, backwards)),
            None => next_clip_focus(&self.bar, self.focus_lead(), self.focus, backwards),
        };
        self.set_focus(next);
    }

    /// What takes the focus before the clip bar: the timeline's thumb with a clip loaded;
    /// in trim mode its handles, unless a trim runs (they are locked then).
    fn focus_lead(&self) -> &'static [ControlId] {
        focus_lead_for(
            self.trim.is_some(),
            self.trim_running(),
            self.player.is_some(),
        )
    }

    /// The keyboard focus on `to`: the rings repaint where they were and where they go.
    fn set_focus(&mut self, to: Option<ControlId>) {
        if to == self.focus {
            return;
        }
        self.focus = to;
        self.parts.push(self.time_area());
        self.parts.push(self.timeline_area());
        if let Some(r) = self.flyout_area() {
            self.parts.push(r);
        }
    }

    fn min_size(&self, lp: LPARAM) {
        let (w, h) = (self.px(MIN_CLIENT_DIP.0), self.px(MIN_CLIENT_DIP.1));
        let outer = frame_outer_for(
            Rect {
                left: 0,
                top: 0,
                right: w,
                bottom: h,
            },
            self.scale * 96 / 100,
        );
        snip_win::message_data::update::<MINMAXINFO>(lp, |info| {
            info.ptMinTrackSize.x = outer.right - outer.left;
            info.ptMinTrackSize.y = outer.bottom - outer.top;
        });
    }

    fn track_leave(&mut self) {
        if self.tracking_leave {
            return;
        }
        let mut track = TRACKMOUSEEVENT {
            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: self.hwnd,
            dwHoverTime: 0,
        };
        // SAFETY: `track` is a live, complete TRACKMOUSEEVENT for our own window.
        self.tracking_leave = unsafe { TrackMouseEvent(&mut track) }.is_ok();
    }

    fn on_timeline(&self, p: Point) -> bool {
        let area = if self.trim.is_some() {
            // The strip and its handles, not the readouts above.
            let side = self.px(HANDLE_DIP);
            let line = self.px(2.0);
            let t = self.layout.timeline;
            Rect {
                left: t.left - side,
                top: t.top - line,
                right: t.right + side,
                bottom: t.bottom + line,
            }
        } else {
            self.timeline_area()
        };
        area.contains(p) && self.player.is_some()
    }

    /// The trim handle under `p`, in trim mode while no trim runs.
    fn handle_at(&self, p: Point) -> Option<ControlId> {
        if self.trim.is_none() || self.trim_running() {
            return None;
        }
        self.timeline.hit_handle(p, self.scale)
    }

    fn dragging_handle(&self) -> bool {
        self.trim.is_some_and(|t| t.drag.is_some())
    }

    /// The frame a click or a drag at `x` on the timeline seeks to: held inside the kept
    /// part in trim mode.
    fn scrub_frame(&self, x: i32) -> u64 {
        seek_frame_at(&self.timeline, x, self.frames, self.span())
    }

    /// The release may be farther along than the last mouse move Windows delivered.
    fn drag_timeline(&mut self, x: i32) -> bool {
        if self.scrubbing.is_some() {
            let f = self.scrub_frame(x);
            if f != self.position {
                self.seek(f);
            }
        } else if let Some(d) = self.trim.and_then(|t| t.drag) {
            let f = d.frame_at(&self.timeline, x, self.frames);
            self.move_handle(d.id, f);
        } else {
            return false;
        }
        true
    }

    fn mouse_move(&mut self, p: Point, now: Instant) {
        self.track_leave();
        self.pointer = Some(p);
        if self.delete_ask_mouse_move(p, now)
            || self.gif_mouse_move(p, now)
            || self.drag_timeline(p.x)
        {
            return;
        }
        if self.dragging_volume {
            if let Some(f) = &self.flyout {
                let v = f.slider.value_at(p.x) / 100.0;
                self.set_volume(v, now);
            }
            return;
        }
        if self.tip_warm.is_some_and(|r| !r.contains(p)) {
            self.tip_warm = None;
        }
        let mut tip = None;
        let open = self.flyout_presence.shown();
        if let Some(f) = self.flyout.as_mut().filter(|_| open) {
            if f.bar.hover(Some(p)) {
                let r = grow(f.bar.rect, dip_to_px(SHADOW_DIP, self.scale));
                self.parts.push(r);
            }
            let slider_over = Self::on_volume_slider(f, p, self.scale);
            tip = f
                .bar
                .controls
                .iter()
                .find(|c| c.rect.contains(p))
                .map(|c| c.id);
            if slider_over != self.volume_slider_hover {
                self.volume_slider_hover = slider_over;
                self.sync_volume_thumb(now);
            }
        } else {
            if self.volume_slider_hover {
                self.volume_slider_hover = false;
                self.sync_volume_thumb(now);
            }
            if self.bar.hover(Some(p)) {
                self.parts.push(self.time_area());
            }
            if tip.is_none() {
                tip = self.bar.hit(p);
            }
        }
        let over = !self.flyout_open() && self.on_timeline(p);
        let handle = if over { self.handle_at(p) } else { None };
        if over != self.timeline_hover || handle != self.handle_hover {
            self.timeline_hover = over;
            self.handle_hover = handle;
            self.sync_timeline_motion(now);
        }
        if over {
            tip = Some(handle.unwrap_or(ControlId::ClipTimeline));
        }
        let warm = self.tip_warm;
        self.rest_on(tip, now);
        if tip.is_none() {
            // Between buttons on the same bar, stay warm so moving onto the next button
            // switches without delay.
            self.tip_warm = warm;
        }
        // The timeline's tooltip, once shown, follows the pointer: coalesced to vsync.
        if over
            && self.tip_presence.shown()
            && self
                .rest
                .is_some_and(|(id, _)| id == ControlId::ClipTimeline)
        {
            self.tip_dirty = true;
        }
    }

    fn left_down(&mut self, p: Point, now: Instant) {
        self.rest_on(None, now);
        self.tip_presence.set(false, now);
        // The focus rings are the keyboard's: a click puts them away.
        self.set_focus(None);
        if self.delete_ask_left_down(p) || self.gif_left_down(p, now) {
            return;
        }
        if let Some(f) = self.flyout.clone().filter(|_| self.flyout_open()) {
            if Self::on_volume_slider(&f, p, self.scale) {
                self.dragging_volume = true;
                self.volume_slider_hover = true;
                self.sync_volume_thumb(now);
                self.capture();
                let v = f.slider.value_at(p.x) / 100.0;
                self.set_volume(v, now);
                return;
            }
            if let Some(id) = f.bar.hit(p) {
                self.press(id);
                return;
            }
            if !f.bar.rect.contains(p) {
                // A click outside closes the flyout and does nothing else (light dismiss),
                // except on the Volume button, whose click closes it too.
                self.close_flyout(now);
            }
            return;
        }
        if let Some(id) = self.bar.hit(p) {
            self.press(id);
            return;
        }
        if let Some(id) = self.handle_at(p) {
            self.grab_handle(id, p, now);
            return;
        }
        if self.on_timeline(p) {
            let was = self.playing;
            if let Some(pl) = self.player.as_mut()
                && was
            {
                pl.pause();
            }
            self.scrubbing = Some(was);
            self.sync_timeline_motion(now);
            self.capture();
            self.parts.push(self.timeline_area());
            let f = self.scrub_frame(p.x);
            self.seek(f);
            return;
        }
        if (self.player.is_some() || self.not_ready && self.stand_in.is_some())
            && fit_video(self.layout.plate, self.video).contains(p)
        {
            self.play_pause(now);
        }
    }

    fn press(&mut self, id: ControlId) {
        self.pressed = Some(id);
        let open = self.flyout_open();
        let bar = match self.flyout.as_mut().filter(|_| open) {
            Some(f) => &mut f.bar,
            None => &mut self.bar,
        };
        if let Some(c) = bar.controls.iter_mut().find(|c| c.id == id) {
            c.state = ControlState::Pressed;
        }
        self.capture();
        self.parts.push(self.time_area());
        if let Some(r) = self.flyout_area() {
            self.parts.push(r);
        }
    }

    fn left_up(&mut self, p: Point, now: Instant) {
        if self.delete_ask_left_up(p, now) || self.gif_left_up(p, now) {
            return;
        }
        let pressed = self.pressed;
        let in_flyout = self.flyout_open();
        if !self.gif_open() && !self.gif_asking() && !self.delete_ask.asking() {
            self.drag_timeline(p.x);
        }
        self.end_drags(now);
        if let Some(id) = pressed {
            let hit = if in_flyout {
                self.flyout.as_ref().and_then(|f| f.bar.hit(p))
            } else {
                self.bar.hit(p)
            };
            if hit == Some(id)
                && let Some(a) = action_of(id)
            {
                self.act(a, now, false);
            }
        }
    }

    /// Lets go of a press, a scrub or the volume's drag.
    fn end_drags(&mut self, now: Instant) {
        if let Some(was) = self.scrubbing.take() {
            if was && let Some(p) = self.player.as_mut() {
                p.play();
            }
            self.playing = was;
            self.set_mark(!was, now);
            self.relayout_bar();
            self.sync_timeline_motion(now);
            self.parts.push(self.timeline_area());
        }
        if let Some(d) = self.trim.as_mut().and_then(|t| t.drag.take()) {
            if d.played
                && let Some(p) = self.player.as_mut()
            {
                p.play();
            }
            self.sync_timeline_motion(now);
            self.parts.push(self.timeline_area());
        }
        if self.dragging_volume {
            self.dragging_volume = false;
            self.sync_volume_thumb(now);
        }
        if let Some(id) = self.pressed.take() {
            for bar in
                std::iter::once(&mut self.bar).chain(self.flyout.as_mut().map(|f| &mut f.bar))
            {
                if let Some(c) = bar.controls.iter_mut().find(|c| c.id == id)
                    && c.state == ControlState::Pressed
                {
                    c.state = ControlState::Normal;
                }
                bar.hover(self.pointer);
            }
            self.parts.push(self.time_area());
            if let Some(r) = self.flyout_area() {
                self.parts.push(r);
            }
        }
        // SAFETY: plain call; releasing a capture we may not hold does nothing.
        let _ = unsafe { ReleaseCapture() };
    }

    fn capture(&self) {
        // SAFETY: our window, on its thread.
        let _ = unsafe { SetCapture(self.hwnd) };
    }

    /// Does `a`, asked for from the keyboard (`keys`) or with the mouse.
    fn act(&mut self, a: ClipAction, now: Instant, keys: bool) {
        if !offered(a, self.bar_state.temporary) {
            info!(?a, "clip: not offered for a temporary clip");
            return;
        }
        info!(?a, "clip");
        match a {
            ClipAction::PlayPause => self.play_pause(now),
            ClipAction::StepBack => self.step(-1, now),
            ClipAction::StepForward => self.step(1, now),
            ClipAction::Mute => self.set_muted(!self.muted, now),
            ClipAction::Volume => {
                if self.flyout_open() {
                    self.close_flyout(now);
                } else {
                    self.open_flyout(now);
                }
            }
            ClipAction::Trim => self.trim_requested(now, keys),
            ClipAction::TrimApply => self.trim_apply(now),
            ClipAction::TrimCancel => self.trim_cancel(now),
            ClipAction::Gif => self.gif_requested(now, keys),
            ClipAction::Copy => self.copy(),
            ClipAction::SaveAs => self.save_as(),
            ClipAction::Share => self.share(),
            ClipAction::OpenFolder => self.open_folder(),
            ClipAction::Delete => self.delete(now),
        }
    }

    fn open_flyout(&mut self, now: Instant) {
        let Some(button) = self.control_rect(ControlId::ClipVolume) else {
            return;
        };
        let mut f = volume_flyout(button, self.scale, self.volume, self.muted);
        f.bar.hover(self.pointer);
        let mut anims = BarAnimations::new(self.animate);
        anims.bar_at_once(&f.bar);
        anims.update(&f.bar, None, now);
        self.flyout_anims = anims;
        self.volume_slider_hover = self
            .pointer
            .is_some_and(|p| Self::on_volume_slider(&f, p, self.scale));
        self.volume_thumb
            .snap(if self.volume_slider_hover { 7.0 } else { 6.0 });
        self.flyout = Some(f);
        self.flyout_presence.set(true, now);
        if self.timeline_hover || self.handle_hover.is_some() {
            self.timeline_hover = false;
            self.handle_hover = None;
            self.sync_timeline_motion(now);
        }
        self.rest_on(None, now);
        if self.focus.is_some() {
            // Opened from the keyboard: the focus goes into it.
            self.set_focus(Some(ControlId::ClipMute));
        }
        self.bar.hover(None);
        self.backdrop = Backdrop::new(0.0);
        if let Some(r) = self.flyout_area() {
            self.parts.push(r);
        }
        self.parts.push(self.time_area());
    }

    fn close_flyout(&mut self, now: Instant) {
        if let Some(r) = self.flyout_area() {
            self.parts.push(r);
        }
        self.flyout_presence.set(false, now);
        self.volume_slider_hover = false;
        self.sync_volume_thumb(now);
        self.rest_on(None, now);
        if self.focus == Some(ControlId::ClipMute) {
            self.set_focus(Some(ControlId::ClipVolume));
        }
        if !self.animate {
            self.flyout = None;
        }
        self.bar.hover(self.pointer);
        self.parts.push(self.time_area());
    }

    // ---------- Copy, Save as, the folder ----------

    /// Runs `job` on a worker that reports back; false when no thread started.
    fn spawn(&self, name: &str, job: impl FnOnce() -> Done + Send + 'static) -> bool {
        let (tx, wake) = (self.tx.clone(), self.wake.clone());
        let spawned = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let _ = tx.send(job());
                wake();
            });
        if let Err(e) = &spawned {
            warn!("clip: no thread for {name}: {e}");
        }
        spawned.is_ok()
    }

    /// A fragmented clip is being remuxed in place, or a window shown at the Stop waits for
    /// its clip: the file is not whole yet.
    fn preparing(&self) -> bool {
        self.not_ready
            || self.loading && self.bar_state.busy.is_some()
            || self.external.is_some() && self.player.is_none()
    }

    fn copy(&mut self) {
        if self.preparing() {
            return;
        }
        self.copy_file(self.path.clone(), ClipTicket::now());
    }

    /// Puts `path` on the clipboard as a file, its copy asked for at `ticket`; the toast says
    /// how it went; nothing when something copied since stays.
    pub(super) fn copy_file(&mut self, path: PathBuf, ticket: ClipTicket) {
        let trim = self.opening_trim.clone();
        let _ = self.spawn("facet-clip-copy", move || {
            let _trim = trim;
            copy_to_clipboard(path, |paths| snip_output::copy_files_asked(paths, ticket))
        });
    }

    fn share_ready(&self) -> bool {
        !self.closed
            && !self.loading
            && !self.preparing()
            && self.player.is_some()
            && !self.saving
            && !self.failed_save
            && !self.deleting
            && self.trim.is_none()
            && !self.trim_running()
            && !self.gif_open()
            && !self.gif_asking()
            && !self.delete_ask.asking()
    }

    fn share(&mut self) {
        use snip_win::share::{Clip, FAILED, Job, PREPARING, Prepared};
        if self.polling_share || self.sharing.as_ref().is_some_and(|job| !job.can_restart()) {
            return;
        }
        if !self.share_ready() {
            self.show_toast(ToastKind::Problem, FAILED);
            return;
        }
        let Some(data) = crate::link::data_dir() else {
            self.show_toast(ToastKind::Problem, FAILED);
            return;
        };
        let folder = snip_ipc::temporary_recordings_folder(&data);
        let path = self.path.clone();
        let guard = self.external.clone();
        self.sharing = None;
        let worker = TempWorker::new();
        match Job::start(self.wake.clone(), move |cancelled| {
            let _worker = worker;
            let _guard = guard;
            Prepared::clip(&folder, Clip::Ready(path), cancelled)
        }) {
            Ok(job) => {
                self.sharing = Some(job);
                self.show_toast(ToastKind::Note, PREPARING);
            }
            Err(_) => self.show_toast(ToastKind::Problem, FAILED),
        }
    }

    fn save_as(&mut self) {
        // One dialog at a time (the keys may come before the dialog disables the window).
        if self.saving || self.preparing() {
            return;
        }
        let path = self.path.clone();
        // The clip's own name, as the GIF's Export suggests it.
        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(SUGGESTED_NAME)
            .to_owned();
        let owner = self.hwnd.0 as isize;
        let guard = self.external.clone();
        let beside = || path.parent().map(Path::to_path_buf).unwrap_or_default();
        let (folder, name) = if guard.is_some() {
            (beside(), format!("{name} - Copy"))
        } else {
            (
                snip_win::recordings_folder(&crate::link::settings().recording.folder)
                    .unwrap_or_else(|_| beside()),
                name,
            )
        };
        // The dialog runs on its own thread (owned by this window, which it disables), so
        // the loop goes on: a recording's bar and this window keep painting. The window may
        // close while the copy runs: the copy goes on to its end and the helper stays for
        // it; only a copy that stalls then is cut. One that fails after its window closed
        // says so in a Windows notification.
        // Counted from here: the window cannot close while its dialog is open, and once the
        // dialog is gone the copy is under way.
        let save = SaveGuard::new(Arc::clone(&self.closing));
        let closing = Arc::clone(&self.closing);
        self.saving = true;
        self.relayout_bar();
        self.saving = self.spawn("facet-clip-save", move || {
            let Some(to) = snip_output::save_video_dialog(owner, &name, &folder) else {
                drop(save);
                return Done::Saved(None);
            };
            save.progressed();
            let saved = copy_clip(&path, &to, guard.is_some(), &|| save.is_cut(), &|| {
                save.progressed()
            });
            drop(guard);
            if !saved && closing.load(Ordering::SeqCst) {
                say_not_saved(&to);
            }
            drop(save);
            Done::Saved(Some(saved))
        });
        if !self.saving {
            self.relayout_bar();
        }
    }

    fn open_folder(&mut self) {
        if self.external.is_some() && self.player.is_none() {
            return;
        }
        let path = self.path.clone();
        let _ = self.spawn("facet-clip-folder", move || {
            let r = snip_win::show_in_folder(&path);
            if let Err(e) = &r {
                warn!("clip: cannot open the folder: {e}");
            }
            Done::Folder(r.is_ok())
        });
    }

    // ---------- Delete ----------

    /// Delete shows disabled: the file is being prepared or opened, saved elsewhere, or
    /// deleted already.
    fn delete_disabled(&self) -> bool {
        self.external.is_some() || self.preparing() || self.loading || self.saving || self.deleting
    }

    /// Delete waits: as [`Self::delete_disabled`], or work in this window still reads the
    /// file (trim mode and its trim, the GIF panel and its export). Their buttons and keys
    /// cover Delete's meanwhile, so it is not cancelling them.
    fn delete_held(&self) -> bool {
        self.delete_disabled()
            || self.closed
            || self.trim.is_some()
            || self.trim_job.is_some()
            || self.strip_job.is_some()
            || self.gif.panel.is_some()
            || self.delete_ask.asking()
    }

    /// Delete: the players let go of the file, then a worker moves it to the Recycle Bin and
    /// reports back ([`Self::deleted`]). Never deleted for good unasked: where the Recycle
    /// Bin cannot take the file, the window asks first, as File Explorer does. A temporary
    /// clip has none ([`offered`]).
    fn delete(&mut self, now: Instant) {
        if self.delete_held() {
            info!("clip: Delete waits for the work on the file");
            return;
        }
        let resume = Resume {
            frame: self.position,
            playing: self.playing,
        };
        // The frame shown stays while the file is moved (and, should it stay, until the
        // player opened again shows its own).
        let player = self.player.take();
        self.stop_strip();
        if self.playing {
            self.playing = false;
            self.play_glyph.set(PLAY_ICON, now, self.animate);
        }
        self.deleting = true;
        self.relayout_bar();
        let path = self.path.clone();
        // Said yes to deleting for good earlier in this window (a removal that failed then):
        // not asked again.
        let for_good = self.delete_ask.said_delete();
        let spawned = self.spawn("facet-clip-delete", move || {
            let release = move || {
                drop(player);
            };
            let remove = |p: &Path| std::fs::remove_file(p);
            let end = delete_clip(
                &path,
                release,
                &snip_win::recycle_file,
                for_good.then_some(&remove as RemoveFile<'_>),
            );
            Done::Deleted(end, resume)
        });
        if !spawned {
            self.deleted(DeleteEnd::Failed, resume, now);
        }
    }

    /// The question's answer: Delete (`for_good`) removes the clip on a worker, its player
    /// still let go, and reports back as a move does; Cancel opens the clip again where it
    /// was.
    fn delete_answered(&mut self, for_good: bool, resume: Resume, now: Instant) {
        if let Some(next) = answer_next(for_good) {
            self.delete_step(next, resume, now);
            return;
        }
        let path = self.path.clone();
        let spawned = self.spawn("facet-clip-delete", move || {
            let remove = |p: &Path| std::fs::remove_file(p);
            Done::Deleted(delete_for_good(&path, &remove), resume)
        });
        if !spawned {
            self.deleted(DeleteEnd::Failed, resume, now);
        }
    }

    /// The work on the file for Delete has ended as `end`.
    fn deleted(&mut self, end: DeleteEnd, resume: Resume, now: Instant) {
        if self.closed {
            self.deleting = false;
            return;
        }
        self.delete_step(delete_next(end), resume, now);
    }

    /// Delete's next step: the window closes as the user's close does (the clip is gone),
    /// asks (the Recycle Bin cannot take it), or stays and opens the clip again where it
    /// was, saying so when the delete failed.
    fn delete_step(&mut self, next: DeleteNext, resume: Resume, now: Instant) {
        match next {
            DeleteNext::Close => {
                self.deleting = false;
                self.close();
            }
            // Delete stays disabled, and the player let go, while the question shows.
            DeleteNext::Ask => self.ask_delete_for_good(resume, now),
            DeleteNext::Reopen { toast } => {
                self.deleting = false;
                if toast {
                    self.show_toast(ToastKind::Problem, DELETE_FAILED);
                }
                let shown = self.shown_image;
                self.images.retain(|(k, _)| Some(*k) == shown);
                // Delete stays disabled while the player opens again; it plays on if it
                // played.
                self.load(Some(resume));
                self.relayout_bar();
            }
        }
    }

    // ---------- The loop ----------

    fn turn(&mut self, now: Instant) {
        while let Ok(d) = self.rx.try_recv() {
            match d {
                Done::Remuxing => {
                    self.set_busy(Some(PREPARING.to_owned()), now);
                    self.relayout_bar();
                    self.show_window();
                }
                Done::Loaded(r, resume, generation) => self.loaded(r, resume, generation, now),
                Done::Copied(Ok(())) => self.show_toast(ToastKind::Done, COPIED),
                Done::Copied(Err(ClipError::Newer)) => {}
                Done::Copied(Err(_)) => self.show_toast(ToastKind::Problem, COPY_FAILED),
                Done::Missing => self.show_toast(ToastKind::Problem, OPEN_FAILED),
                Done::Saved(Some(true)) => {
                    self.failed_save = false;
                    self.saving = false;
                    self.relayout_bar();
                    self.show_toast(ToastKind::Done, SAVED);
                }
                Done::Saved(Some(false)) => {
                    self.failed_save = true;
                    self.saving = false;
                    self.relayout_bar();
                    self.show_toast(ToastKind::Problem, SAVE_FAILED);
                }
                Done::Saved(None) => {
                    self.saving = false;
                    self.relayout_bar();
                }
                Done::Folder(true) => {}
                Done::Folder(false) => self.show_toast(ToastKind::Problem, FOLDER_FAILED),
                Done::Deleted(end, resume) => self.deleted(end, resume, now),
                Done::StripLoaded(r, generation, path) => self.strip_loaded(r, generation, &path),
                Done::TrimProgress(id, percent) => self.trim_percent(id, percent, now),
                Done::Trimmed(id, end) => self.trimmed(id, end, now),
                Done::GifEstimated(id, sizes) => self.gif_estimated(id, sizes, now),
                Done::GifProgress(id, percent) => self.gif_progress(id, percent, now),
                Done::GifEnded(id, end) => self.gif_ended(id, end, now),
            }
        }
        if !self.shown && !self.ahead && now >= self.opened + SHOW_ANYWAY {
            self.show_window();
        }
    }

    fn bar_moving(&self, now: Instant) -> bool {
        self.anims.running(now)
            || self.bar_swap.running(now)
            || self.busy_presence.running(now)
            || self.play_glyph.running(now, self.animate)
            || self.mute_glyph.running(now, self.animate)
    }

    fn flyout_moving(&self, now: Instant) -> bool {
        self.flyout_presence.running(now)
            || self.flyout_anims.running(now)
            || self.volume_thumb.running(now, self.animate)
            || (self.flyout.is_some() && self.mute_glyph.running(now, self.animate))
    }

    fn timeline_moving(&self, now: Instant) -> bool {
        self.timeline_track.running(now, self.animate)
            || self.timeline_thumb.running(now, self.animate)
            || self.handle_blends[0].running(now, self.animate)
            || self.handle_blends[1].running(now, self.animate)
    }

    fn needs_frame(&self, now: Instant) -> bool {
        if self.closed {
            return false;
        }
        if !self.shown {
            // Waiting for the first frame (woken by `Player::set_wake`), or showing the stand-in.
            return self.player.as_ref().is_some_and(Player::has_update)
                || self.stand_in_due.is_some();
        }
        let toast_moves = self.toast.as_ref().is_some_and(|t| {
            toast_moving(
                now.saturating_duration_since(t.since),
                t.kind.hold(),
                None,
                self.animate,
            ) || t.replacing.is_some()
        });
        self.whole
            || !self.parts.is_empty()
            || self.open_trace.due().is_some_and(|t| now >= t)
            || self.player.as_ref().is_some_and(Player::has_update)
            || self.strip_fading(now)
            || trim_progress(&self.trim_presence, now) != self.layout_k
            || self.bar_moving(now)
            || self.flyout_moving(now)
            || self.timeline_moving(now)
            || self.mark.running(now, self.animate)
            || self.first_image.running(now, self.animate)
            || self.moving.image
            || self.moving.bar
            || self.moving.flyout
            || self.moving.timeline
            || self.moving.mark
            || self.moving.strip
            || self.moving.toast
            || self
                .tip
                .as_ref()
                .is_some_and(|tip| fade_due(tip.shown(), tip.whole(), &[&self.tip_presence], now))
            || self.tip_due(now)
            || self.tip_dirty
            || toast_moves
            || self.gif.moving(now, self.animate)
            || self.delete_ask.moving(now)
    }

    fn next_due(&self, now: Instant) -> Option<Instant> {
        if self.closed {
            return None;
        }
        let show = (!self.shown && !self.ahead).then_some(self.opened + SHOW_ANYWAY);
        let toast = self.toast.as_ref().map(|t| {
            let leaves = t.since + toast_leaves(t.kind.hold(), None, self.animate);
            if now < leaves {
                leaves
            } else {
                t.since + toast_gone(t.kind.hold(), None, self.animate)
            }
        });
        let tip = self
            .rest
            .filter(|_| !self.tip_presence.shown())
            .map(|(_, t)| t + self.hover_time);
        [show, toast, tip, self.open_trace.due()]
            .into_iter()
            .flatten()
            .min()
    }

    fn frame(&mut self, now: Instant) {
        if self.closed {
            return;
        }
        if let Some((texture, duration_ms)) = self.stand_in_due.take() {
            self.show_stand_in(&texture, duration_ms);
            return;
        }
        if let Some((frames, gap)) = self.open_trace.frame(now) {
            info!(
                frames,
                longest_gap_ms = gap.as_secs_f64() * 1000.0,
                playable = self.player.is_some(),
                "clip: open traced"
            );
        }
        self.take_frame(now);
        self.follow_player(now);
        // Trim mode's strip coming or going: the plate gives way while the clip bar stays put.
        let k = trim_progress(&self.trim_presence, now);
        if k != self.layout_k {
            self.layout_k = k;
            if k <= 0.0 {
                self.leaving = None;
            }
            self.relayout_trim_step();
        }
        if !self.shown && self.shown_image.is_some() {
            self.show_window();
            return;
        }
        // Each motion group repaints while running and once more on the frame it settles.
        let bar_moves = self.bar_moving(now);
        let flyout_moves = self.flyout_moving(now);
        let timeline_moves = self.timeline_moving(now);
        let mark_moves = self.mark.running(now, self.animate);
        let image_moves = self.first_image.running(now, self.animate);
        let strip_moves = self.strip_fading(now);
        if image_moves || self.moving.image {
            self.parts.push(self.layout.plate);
        }
        if !image_moves {
            self.first_image = match self.first_image {
                FirstImage::Since(_) => FirstImage::Settled,
                other => other,
            };
            // The player's frame is in whole: the stand-in under it goes.
            if self.first_image == FirstImage::Settled && self.shown_image.is_some() {
                self.stand_in = None;
            }
        }
        if bar_moves || self.moving.bar {
            self.parts.push(self.time_area());
        }
        if (flyout_moves || self.moving.flyout)
            && let Some(r) = self.flyout_area()
        {
            self.parts.push(r);
        }
        if timeline_moves || self.moving.timeline {
            self.parts.push(self.timeline_area());
        }
        if mark_moves || self.moving.mark {
            self.parts.push(self.mark_area());
        }
        if strip_moves || self.moving.strip {
            self.parts.push(self.timeline_area());
        }
        self.moving = Moving {
            bar: bar_moves,
            flyout: flyout_moves,
            timeline: timeline_moves,
            mark: mark_moves,
            image: image_moves,
            strip: strip_moves,
            // [`State::toast_frame`]'s own.
            toast: self.moving.toast,
        };
        if !self.busy_presence.shown() && !self.busy_presence.running(now) {
            self.busy_ghost = None;
        }
        if !self.flyout_presence.shown() && self.flyout.is_some() {
            if let Some(r) = self.flyout_area() {
                self.parts.push(r);
            }
            if !self.flyout_presence.running(now) {
                self.flyout = None;
            }
        }
        self.gif_frame(now);
        self.delete_ask_frame(now);
        self.toast_frame(now);
        self.tip_frame(now);
        if self.shown {
            self.paint(now);
        }
    }

    // ---------- The toast ----------

    /// Shows `text` as the toast. One still showing gives its place to it as the toast
    /// window's does: no second entrance, the content cross-fades ([`bar_toast_replaced`]).
    fn show_toast(&mut self, kind: ToastKind, text: &str) {
        let now = Instant::now();
        if let Some(t) = self.toast_shown(now) {
            self.parts.push(t.area());
        }
        let old = self.toast.take();
        let kept = old.as_ref().and_then(|t| {
            bar_toast_replaced(
                now.saturating_duration_since(t.since),
                t.kind.hold(),
                None,
                self.animate,
            )
        });
        let (since, replacing) = match (kept, old) {
            (Some(d), Some(o)) => (
                now.checked_sub(d).unwrap_or(now),
                Some(ReplacedToast {
                    kind: o.kind,
                    text: o.text,
                    measured: o.measured,
                    at: now,
                }),
            ),
            _ => (now, None),
        };
        self.toast = Some(ShownToast {
            since,
            kind,
            text: text.to_owned(),
            measured: measured(&self.renderer, text, self.scale),
            replacing,
        });
        if let Some(t) = self.toast_shown(now) {
            self.parts.push(t.area());
        }
    }

    /// Where the toast stands: under the plate's top edge.
    fn toast_anchor(&self) -> ToastAnchor {
        let plate = self.layout.plate;
        ToastAnchor {
            bar: Rect {
                left: plate.left,
                top: 0,
                right: plate.right,
                bottom: plate.top + self.px(TOAST_INSET_DIP),
            },
            side: ToastSide::Below,
        }
    }

    /// The toast the one showing took the place of, at rest where it stood, and how far its
    /// content has cross-faded into the new one's (1.0 once over).
    fn toast_replacing(&self, now: Instant) -> Option<(BarToast<'_>, f32)> {
        let r = self.toast.as_ref()?.replacing.as_ref()?;
        let k = replace_progress(r.at, now);
        let anchor = self.toast_anchor();
        let (text, at) = r.measured;
        let toast = BarToast {
            message: ToastMessage {
                kind: r.kind,
                text: &r.text,
            },
            anchor,
            rest: bar_toast_rect(
                anchor,
                self.layout.plate,
                self.scale,
                text.rescaled(at, self.scale),
            ),
            offset: 0,
            opacity: 255,
            scale: self.scale,
        };
        Some((toast, k))
    }

    /// Paints the toast showing at `now` (`t`), cross-fading from the one it replaced.
    fn paint_toast(&self, p: &mut Painter<'_>, t: &BarToast<'_>, now: Instant) {
        match self.toast_replacing(now).filter(|(_, k)| *k < 1.0) {
            Some((from, k)) => {
                paint_bar_toast_replacing(p, &from, t, k, self.dark, &self.toast_backdrop);
            }
            None => paint_bar_toast(p, t, self.dark, &self.toast_backdrop, None),
        }
    }

    fn toast_shown(&self, now: Instant) -> Option<BarToast<'_>> {
        let t = self.toast.as_ref()?;
        let plate = self.layout.plate;
        let anchor = self.toast_anchor();
        let (text, at) = t.measured;
        bar_toast(
            anchor,
            ToastMessage {
                kind: t.kind,
                text: &t.text,
            },
            text.rescaled(at, self.scale),
            plate,
            self.scale,
            now.saturating_duration_since(t.since),
            None,
            self.animate,
        )
    }

    /// A toast that moves repaints its area, and once more where it came to rest; one that
    /// has gone, a last time.
    fn toast_frame(&mut self, now: Instant) {
        let moved = std::mem::take(&mut self.moving.toast);
        let Some(t) = &self.toast else {
            return;
        };
        let (since, hold) = (now.saturating_duration_since(t.since), t.kind.hold());
        let moves = toast_moving(since, hold, None, self.animate);
        let area = self.toast_shown(now).map(|t| t.area());
        match area {
            None => {
                // Gone: its last place repaints without it.
                let last = self.toast_rest_area();
                self.toast = None;
                if let Some(r) = last {
                    self.parts.push(r);
                }
            }
            Some(r) => {
                // While the content cross-fades, the old one's place too (it may be wider);
                // once over, a last time without it.
                let replacing = self.toast_replacing(now).map(|(from, k)| (from.area(), k));
                if let Some((old, k)) = replacing {
                    self.parts.push(r);
                    self.parts.push(old);
                    if k >= 1.0
                        && let Some(t) = &mut self.toast
                    {
                        t.replacing = None;
                    }
                } else if moves || moved {
                    self.parts.push(r);
                }
                self.moving.toast = moves;
            }
        }
    }

    /// Where the toast showing rests, shadow included.
    fn toast_rest_area(&self) -> Option<Rect> {
        let t = self.toast.as_ref()?;
        let plate = self.layout.plate;
        let (text, at) = t.measured;
        let toast = bar_toast(
            self.toast_anchor(),
            ToastMessage {
                kind: t.kind,
                text: &t.text,
            },
            text.rescaled(at, self.scale),
            plate,
            self.scale,
            Duration::ZERO,
            None,
            false,
        )?;
        Some(toast.at_rest().area())
    }

    // ---------- The tooltip ----------

    fn rest_on(&mut self, id: Option<ControlId>, now: Instant) {
        if self.rest.map(|(r, _)| r) == id {
            if id.is_none() {
                self.tip_warm = None;
            }
            return;
        }
        if let Some(new_id) = id
            && self.tip_warm.is_some()
        {
            // Warm handoff: swap the tooltip on the next display frame without hover delay
            // or a fade-out/fade-in blink.
            self.rest = Some((new_id, now));
            self.tip_dirty = true;
            return;
        }
        self.rest = id.map(|id| (id, now));
        self.tip_dirty = false;
        if id.is_none() {
            self.tip_warm = None;
        }
        self.tip_presence.set(false, now);
    }

    fn tip_due(&self, now: Instant) -> bool {
        self.rest
            .is_some_and(|(_, t)| !self.tip_presence.shown() && now >= t + self.hover_time)
    }

    /// The tooltip: shown once the pointer has rested on a button for the hover time (or at
    /// once on a warm bar), in a layer of its own over the window, faded in and out.
    fn tip_frame(&mut self, now: Instant) {
        let want = std::mem::take(&mut self.tip_dirty) || self.tip_due(now);
        if want
            && let Some((id, _)) = self.rest
            && let Err(e) = self.show_tip(id, now)
        {
            warn!("clip: tooltip: {e}");
            self.tip = None;
        }
        let opacity = match self.tip_presence.at(now) {
            Some(a) => a.opacity,
            None if self.tip_presence.shown() => 1.0,
            None => 0.0,
        };
        if let Some(layer) = self.tip.as_mut() {
            if opacity <= 0.0 {
                layer.hide();
            } else {
                layer.set_opacity(opacity);
                layer.show();
            }
        }
    }

    fn show_tip(&mut self, id: ControlId, now: Instant) -> Result<(), WinError> {
        let mut origin = POINT::default();
        // SAFETY: our window; `origin` is a live local.
        let _ = unsafe { ClientToScreen(self.hwnd, &mut origin) };
        let (t, warm_area) = if id == ControlId::ClipTimeline {
            // The time of the frame a click under the pointer seeks to.
            let tip = self.pointer.map(|p| {
                let row = self.layout.timeline.translate(origin.x, origin.y);
                let bounds = cursor_work_area().map_or(row, |(w, _)| w);
                let ms = self.ms_of(self.scrub_frame(p.x));
                timeline_tooltip(row, p.x + origin.x, ms, self.scale, bounds)
            });
            (tip, self.timeline_area())
        } else if is_handle(id) {
            // Over the handle and its readout.
            let tip = self.timeline.handles(self.scale).map(|(start, end)| {
                let (r, text) = if id == ControlId::TrimStart {
                    (start, START_HANDLE)
                } else {
                    (end, END_HANDLE)
                };
                let r = r.translate(origin.x, origin.y);
                let bounds = cursor_work_area().map_or(r, |(w, _)| w);
                let above = (r.top - self.px(READOUT_ROOM_DIP), r.bottom);
                tooltip_above(text, (r.left + r.right) / 2, above, self.scale, bounds)
            });
            (tip, self.timeline_area())
        } else {
            let (bar, area) = match self
                .flyout
                .as_ref()
                .filter(|_| self.flyout_presence.shown())
            {
                Some(f) => (&f.bar, f.bar.rect),
                None => (&self.bar, self.layout.bar),
            };
            let screen_bar = bar.translate(origin.x, origin.y);
            let bounds = cursor_work_area().map_or(screen_bar.rect, |(w, _)| w);
            (tooltip_for(&screen_bar, id, bounds), area)
        };
        let Some(t) = t else {
            self.rest = None;
            return Ok(());
        };
        self.tip_warm = Some(warm_area);
        if self.tip.is_some() && self.tip_shown.as_ref() == Some(&t) {
            self.tip_presence.set(true, now);
            return Ok(());
        }
        let reach = self.px(SHADOW_DIP);
        let window = grow(t.rect, reach);
        let mut layer = match self.tip.take() {
            Some(mut l) if l.usable_with(&self.renderer) => {
                l.place(window)?;
                l
            }
            _ => Layer::new(&self.renderer, w!("Facet tooltip"), window)?,
        };
        let local = Tooltip {
            text: t.text.clone(),
            rect: t.rect.translate(-window.left, -window.top),
            crumb: t.crumb,
        };
        let (dark, scale, backdrop) = (self.dark, self.scale, &self.tip_backdrop);
        layer.paint(|p| paint_tooltip_with(p, &local, dark, scale, 1.0, backdrop))?;
        self.tip = Some(layer);
        self.tip_shown = Some(t);
        self.tip_presence.set(true, now);
        Ok(())
    }

    // ---------- Painting ----------

    fn needs_recovery(&self) -> bool {
        self.built_on != self.renderer.generation() || self.renderer.device_lost()
    }

    /// After a graphics reset: a new swap chain, and the player again on the new device at
    /// the frame it was on.
    fn recover(&mut self) -> bool {
        self.target = None;
        self.images.clear();
        self.stand_in = None;
        self.shown_image = None;
        self.shown_texture = None;
        self.shown_frame = None;
        let old = self.player.take();
        let resume = old.as_ref().map(|p| Resume {
            frame: p.position_frame(),
            playing: p.is_playing(),
        });
        if let Some(p) = old {
            drop_elsewhere("facet-clip-close", p);
        }
        let r = &self.renderer;
        match r
            .recover_if_lost()
            .and_then(|_| r.for_paced_window(self.hwnd.0 as isize, true))
        {
            Ok(t) => {
                self.built_on = self.renderer.generation();
                self.target = Some(t);
                self.whole = true;
                self.backdrop = Backdrop::new(0.0);
                self.toast_backdrop = Backdrop::new(0.0);
                self.tip = None;
                if resume.is_some() {
                    info!("clip: graphics device recovered; the player opens again");
                    self.load(resume);
                }
                // The strip's frames were on the lost device: made again.
                self.stop_strip();
                self.thumbs.clear();
                if self.trim.is_some() {
                    self.request_strip();
                }
                true
            }
            Err(e) => {
                warn!("clip: cannot recover from the graphics reset: {e}");
                false
            }
        }
    }

    /// Paints what waits (its parts, or everything) and presents it.
    fn paint(&mut self, now: Instant) {
        if !self.whole && self.parts.is_empty() {
            return;
        }
        if self.needs_recovery() && !self.recover() {
            return;
        }
        let Some(mut target) = self.target.take() else {
            return;
        };
        // Drain swap-chain waitable signals and defer when visible and still busy so a
        // multi-window tick never blocks on `Present(1, 0)`.
        let ready = target.frame_ready();
        // SAFETY: plain query on our own window handle.
        let visible = self.shown && unsafe { IsWindowVisible(self.hwnd) }.as_bool();
        if visible && !ready && self.paint_deferred < MAX_FRAME_DEFERS {
            self.paint_deferred += 1;
            self.target = Some(target);
            return;
        }
        self.paint_deferred = 0;
        let client = self.client_rect();
        let partial = !self.whole && target.can_present_parts();
        self.anims.update(&self.bar, None, now);
        self.sync_bar_swap(now);
        if let Some(f) = &self.flyout {
            self.flyout_anims.update(&f.bar, None, now);
        }
        self.gif_update_anims(now);
        self.delete_ask_update_anims(now);
        if let Some(r) = self.trim.map(|t| t.range).or(self.leaving) {
            let fps = self.fps();
            if !self
                .trim_readouts_cache
                .as_ref()
                .is_some_and(|(cr, cf, _)| *cr == r && *cf == fps)
            {
                self.trim_readouts_cache = Some((r, fps, trim_readouts(r, fps)));
            }
        }
        let areas = if partial {
            merge(&mut self.parts, &client);
            self.parts.as_slice()
        } else {
            std::slice::from_ref(&client)
        };
        let painted = target.begin().and_then(|mut p| {
            for area in areas {
                p.clip(RectF::from(*area), |p| {
                    p.clear([0, 0, 0, 0]);
                    self.paint_scene(p, *area, now);
                });
            }
            p.finish()
        });
        let presented = painted.and_then(|()| match (partial, visible && ready) {
            (true, _) if areas.is_empty() => Ok(()),
            (true, true) => target.present_parts_immediate(areas),
            (true, false) => target.present_parts(areas),
            (false, true) => target.present_immediate(),
            (false, false) => target.present(),
        });
        self.target = Some(target);
        self.parts.clear();
        self.whole = false;
        if let Err(e) = presented {
            warn!("clip: cannot paint: {e}");
            if self.needs_recovery() {
                self.recover();
            }
        }
    }

    fn paint_scene(&self, p: &mut Painter<'_>, area: Rect, now: Instant) {
        let scale = self.scale;
        let px = |dip: f32| dip_to_px(dip, scale) as f32;
        if snip_render::window::frame_paints_base(self.mica) {
            let base = snip_render::window::mica_base(self.dark);
            p.fill_rect(RectF::from(area), base);
        }
        // The video on its black plate (culled when dirty `area` only touches controls).
        let image = self
            .shown_image
            .and_then(|k| self.images.iter().find(|(key, _)| *key == k))
            .map(|(_, i)| i);
        let first = self.first_image.opacity(now, self.animate);
        if self.layout.plate.intersect(&area).is_some() {
            let plate = RectF::from(self.layout.plate);
            let playing = self.playing;
            let video = self.video;
            let dest = fit_video(self.layout.plate, video);
            p.clip_round_rect(plate, px(PLATE_RADIUS_DIP), |p| {
                p.fill_rect(plate, [0x00, 0x00, 0x00, 0xff]);
                // The recording's first frame until the player's, which fades in over it.
                if let Some(i) = self
                    .stand_in
                    .as_ref()
                    .filter(|_| stand_in_shows(image.is_some(), first))
                {
                    let s = i.size();
                    let src = Rect {
                        left: 0,
                        top: 0,
                        right: s.w as i32,
                        bottom: s.h as i32,
                    };
                    p.bitmap(i, src, RectF::from(dest));
                }
                if let Some(i) = image {
                    let s = i.size();
                    let src = Rect {
                        left: 0,
                        top: 0,
                        right: s.w as i32,
                        bottom: s.h as i32,
                    };
                    let draw = |p: &mut Painter<'_>| {
                        if playing || self.trim_presence.running(now) {
                            p.bitmap_quick(i, src, RectF::from(dest));
                        } else {
                            p.bitmap(i, src, RectF::from(dest));
                        }
                    };
                    if first < 1.0 {
                        p.opacity_within(RectF::from(dest), first, draw);
                    } else {
                        draw(p);
                    }
                }
            });
        }
        // The play mark on the paused video, coming in with the first frame.
        let mark = self.mark.at(now, self.animate) * first;
        if mark > 0.0 && image.is_some() && self.mark_area().intersect(&area).is_some() {
            paint_play_mark(
                p,
                self.mark_centre(),
                px(MARK_DIP) / 2.0,
                px(MARK_GLYPH_DIP),
                mark,
            );
        }
        // The timeline (culled when dirty `area` only touches the video plate or bar).
        let timeline_rect = self.timeline_area();
        if timeline_rect.intersect(&area).is_some() {
            let thumb = if self.scrubbing.is_some() {
                ControlState::Pressed
            } else if self.timeline_hover {
                ControlState::Hovered
            } else {
                ControlState::Normal
            };
            // The strip shows its range (the last one as it goes), the track the clip's; on the
            // way in or out each fades as the row changes height.
            let strip = self.trim.map(|t| t.range).or(self.leaving);
            let k = self.layout_k;
            let readouts = strip.and_then(|r| {
                self.trim_readouts_cache
                    .as_ref()
                    .filter(|(cr, cf, _)| *cr == r && *cf == self.fps())
                    .map(|(_, _, cached)| {
                        cached
                            .each_ref()
                            .map(|(time, frame)| (time.as_str(), frame.as_str()))
                    })
            });
            // The strip's frames once all of them are there (stack array, zero heap alloc).
            let frames_arr: Option<[&Image; STRIP_CELLS]> =
                if strip.is_some() && self.thumbs.len() == STRIP_CELLS {
                    Some(std::array::from_fn(|i| &self.thumbs[i]))
                } else {
                    None
                };
            let frames: &[&Image] = frames_arr.as_ref().map_or(&[], |a| a.as_slice());
            let view = TimelineView {
                dark: self.dark,
                accent: self.accent,
                scale_percent: scale,
                hovered: self.timeline_hover || self.scrubbing.is_some(),
                thumb,
                focus: self.focus,
                frames,
                frames_opacity: self.strip_fade(now),
                readouts,
            };
            let row = self.layout.timeline;
            let around = RectF::from(timeline_rect);
            let track_dip = self.timeline_track.at(now, self.animate);
            let thumb_dip = self.timeline_thumb.at(now, self.animate);
            let handle_looks = [0, 1].map(|i| {
                (
                    self.handle_blends[i].state(),
                    self.handle_blends[i].blend_at(now, self.animate),
                )
            });
            let faded =
                |p: &mut Painter<'_>, opacity: f32, t: &TimelineBar, v: &TimelineView<'_>| {
                    if opacity >= 1.0 {
                        t.paint_smooth(p, v, track_dip, thumb_dip, handle_looks);
                    } else if opacity > 0.0 {
                        p.opacity_within(around, opacity, |p| {
                            t.paint_smooth(p, v, track_dip, thumb_dip, handle_looks);
                        });
                    }
                };
            match strip {
                Some(r) if k < 1.0 => {
                    let track = timeline_bar(row, self.frames.max(1), self.position, None);
                    let plain = TimelineView {
                        frames: &[],
                        readouts: None,
                        ..view
                    };
                    faded(p, 1.0 - k, &track, &plain);
                    let kept = Some((r.first, r.last));
                    let t = timeline_bar(row, self.frames.max(1), self.position, kept);
                    faded(p, k, &t, &view);
                }
                _ => self
                    .timeline
                    .paint_smooth(p, &view, track_dip, thumb_dip, handle_looks),
            }
        }
        // The clip bar, volume flyout, GIF UI, and modal dialogs.
        let need_bar = self.time_area().intersect(&area).is_some();
        let need_flyout = self.flyout.is_some()
            && self
                .flyout_area()
                .is_some_and(|r| r.intersect(&area).is_some());
        let need_gif = self.gif.has_visible_ui();
        let need_delete = self.delete_ask.visible();
        if need_bar || need_flyout || need_gif || need_delete {
            let motion = self.anims.motion(now);
            let look = ClipLook {
                dark: self.dark,
                accent: self.accent,
                focus: self.focus,
                motion: &motion,
                backdrop: &self.backdrop,
                behind: None,
            };
            if need_bar {
                let live_opacity = self.bar_swap.live(now).map_or(1.0, |a| a.opacity);
                let swap_ghost = self.bar_swap.ghost(now);
                let ghost_ref = swap_ghost
                    .as_ref()
                    .map(|(pair, a)| (&pair.0, &pair.1, a.opacity));
                let busy_fade = match self.busy_presence.at(now) {
                    Some(a) => a.opacity.clamp(0.0, 1.0),
                    None if self.busy_presence.shown() => 1.0,
                    None => 0.0,
                };
                let busy_text = self
                    .bar_state
                    .busy
                    .as_deref()
                    .or(self.busy_ghost.as_deref());
                let mut glyph_fades = [(ControlId::ClipPlay, '\0', 0.0f32); 2];
                let mut glyph_len = 0usize;
                if let Some((old, k)) = self.play_glyph.fade_at(now, self.animate) {
                    glyph_fades[glyph_len] = (ControlId::ClipPlay, old, k);
                    glyph_len += 1;
                }
                if let Some((old, k)) = self.mute_glyph.fade_at(now, self.animate) {
                    glyph_fades[glyph_len] = (ControlId::ClipVolume, old, k);
                    glyph_len += 1;
                }
                self.bar_state.paint_smooth(
                    p,
                    &self.bar,
                    &look,
                    live_opacity,
                    ghost_ref,
                    busy_fade,
                    busy_text,
                    &glyph_fades[..glyph_len],
                );
            }
            if need_flyout && let Some(f) = &self.flyout {
                let mut m = self.flyout_anims.motion(now);
                self.flyout_presence.set_motion(&mut m, now);
                let look = ClipLook { motion: &m, ..look };
                let vol_thumb = self.volume_thumb.at(now, self.animate);
                let mute_fade = self
                    .mute_glyph
                    .fade_at(now, self.animate)
                    .map(|(old, k)| (ControlId::ClipMute, old, k));
                f.paint_smooth(p, &look, vol_thumb, mute_fade);
            }
            if need_gif {
                self.paint_gif_panel(p, &look, now);
            }
            // The toast, over the plate.
            if let Some(t) = self.toast_shown(now)
                && t.area().intersect(&area).is_some()
            {
                self.paint_toast(p, &t, now);
            }
            if need_gif {
                self.paint_gif_dialog(p, &look, now);
            }
            if need_delete {
                self.paint_delete_ask(p, &look, now);
            }
        } else if let Some(t) = self.toast_shown(now)
            && t.area().intersect(&area).is_some()
        {
            self.paint_toast(p, &t, now);
        }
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

/// The frame a paused playhead stands on: the one on screen. A player paused mid-play may
/// still hand over a frame it made before the pause, so its last reported position can be a
/// frame or more off the picture. While a seek is on its way (or before any frame came) the
/// playhead is the frame sought.
fn paused_playhead(position: u64, shown: Option<u64>, awaiting: bool) -> u64 {
    match shown {
        Some(n) if !awaiting => n,
        _ => position,
    }
}

/// Where Left or Right (`by` frames) goes from a paused playhead: `None` when that is outside
/// `span` (the clip, or the kept part in trim mode) or no move.
fn step_target(
    position: u64,
    shown: Option<u64>,
    awaiting: bool,
    by: i64,
    span: (u64, u64),
) -> Option<u64> {
    let from = paused_playhead(position, shown, awaiting);
    let to = from.saturating_add_signed(by);
    (to != from && (span.0..=span.1).contains(&to)).then_some(to)
}

/// Clip and merge in place. The first `n` entries are the output so far, always
/// fitting in the prefix already read. Swap-remove within that prefix only.
fn merge(parts: &mut Vec<Rect>, client: &Rect) {
    let mut n = 0;
    for next in 0..parts.len() {
        let Some(mut r) = parts[next].intersect(client) else {
            continue;
        };
        while let Some(i) = parts[..n].iter().position(|o| o.intersect(&r).is_some()) {
            r = r.union(&parts[i]);
            n -= 1;
            parts[i] = parts[n];
        }
        parts[n] = r;
        n += 1;
    }
    parts.truncate(n);
}

fn copy_to_clipboard(
    path: PathBuf,
    publish: impl FnOnce(&[PathBuf]) -> Result<(), ClipError>,
) -> Done {
    // CF_HDROP accepts even a missing path and would replace a usable clipboard.
    if !path.is_file() {
        return Done::Missing;
    }
    let r = publish(&[path]);
    if let Err(e) = &r {
        warn!("clip: cannot copy the file: {e}");
    }
    Done::Copied(r)
}

/// A different name can refer to the same file. Refuse an unreadable
/// destination too, since we cannot establish that it is safe to replace.
fn separate_destination(src: &Path, to: &Path) -> bool {
    let target = match std::fs::File::open(to) {
        Ok(file) => file,
        Err(e) => return e.kind() == std::io::ErrorKind::NotFound,
    };
    let Ok(source) = std::fs::File::open(src) else {
        return false;
    };
    matches!(crate::clip_file::same_file(&source, &target), Ok(false))
}

/// Save as: the clip copied to `to` as it is (no re-encode), through a temporary file in
/// the same folder, so a failed or cut copy (`cut`) leaves nothing half-written; each block
/// is told to `progressed`. Saving onto itself is done already.
fn copy_clip(
    from: &Path,
    to: &Path,
    external: bool,
    cut: &dyn Fn() -> bool,
    progressed: &dyn Fn(),
) -> bool {
    let Ok(destination) = snip_media::Destination::checked(to) else {
        return false;
    };
    if external && !separate_destination(from, to) {
        return false;
    }
    let same = match (std::fs::canonicalize(from), std::fs::canonicalize(to)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    };
    if same {
        return true;
    }
    match std::fs::File::open(from) {
        Ok(mut src) => copy_through_temp(&mut src, destination, cut, progressed),
        Err(e) => {
            warn!(code = e.raw_os_error(), "clip: cannot read source for save");
            false
        }
    }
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
mod tests {
    use super::*;
    use crate::test_dir::TestDir;

    #[test]
    fn motion_pass_handle_press_interrupts_hover_at_once() {
        let t = Instant::now();
        let mut look = StateBlend::new(ControlState::Normal);
        look.set(ControlState::Hovered, t, true);
        let down = t + STATE_BLEND / 4;
        assert!(look.set(ControlState::Pressed, down, true));
        assert!(!look.running(down, true));
        look.set(ControlState::Hovered, down, true);
        assert_eq!(
            look.blend_at(down, true),
            Some((ControlState::Pressed, 0.0))
        );
        assert!(!look.running(down + STATE_BLEND, true));
    }

    #[test]
    fn motion_pass_play_mark_reverses_at_the_same_speed() {
        let t = Instant::now();
        let mark = Fade {
            shown: false,
            from: 0.5,
            since: t,
        };
        assert_eq!(mark.at(t + MARK_FADE / 4, true), 0.25);
        assert!(!mark.running(t + MARK_FADE / 2, true));
        assert_eq!(mark.at(t, false), 0.0);
    }

    #[test]
    fn windows_review_external_validation_has_a_limit() {
        let mut slots: Vec<_> = (0..MAX_VALIDATING)
            .map(|_| Validation::begin().unwrap())
            .collect();
        assert!(Validation::begin().is_err());
        slots.pop();
        assert!(Validation::begin().is_ok());
    }

    #[test]
    fn windows_review_failed_decoder_releases_the_source_and_retries() {
        let dir = TestDir::new("decoder-failure");
        let path = std::path::absolute(dir.join("valid.mp4")).unwrap();
        std::fs::write(&path, b"\0\0\0\x08ftyp\0\0\0\x09moov1\0\0\0\x09mdat2").unwrap();
        let guard = ExternalSource::default();
        assert!(load_external(&guard, &path, &|| false, || Err::<(), _>(())).is_err());
        assert!(guard.get().is_none());
        let moved = path.with_extension("tmp");
        std::fs::rename(&path, &moved).unwrap();
        std::fs::rename(&moved, &path).unwrap();
        assert!(load_external(&guard, &path, &|| true, || Ok::<_, ()>(())).is_err());
        load_external(&guard, &path, &|| false, || Ok::<_, ()>(())).unwrap();
        assert!(guard.get().is_some());
    }

    #[test]
    fn external_clip_actions_respect_the_right_edge_and_never_offer_delete() {
        for scale in [100, 125, 150, 175, 200] {
            let client = Size {
                w: 640 * scale / 100,
                h: 340 * scale / 100,
            };
            let layout = clip_layout(client, scale);
            let mut state = bar_state();
            state.duration_ms = 9 * 3600 * 1000;
            for external in [false, true] {
                for loaded in [false, true] {
                    let mut bar = clip_bar(layout.bar, scale, &state);
                    file_actions(&mut bar, external, loaded, loaded);
                    assert!(
                        bar.controls
                            .windows(2)
                            .all(|p| p[0].rect.right <= p[1].rect.left),
                        "{bar:?}"
                    );
                    assert_eq!(bar.controls.last().unwrap().rect.right, bar.rect.right);
                    let button = |id| bar.controls.iter().find(|c| c.id == id);
                    assert_eq!(button(ControlId::ClipDelete).is_some(), !external);
                    let share = button(ControlId::ClipShare).unwrap();
                    assert_eq!(share.tooltip, snip_win::share::LABEL);
                    assert_eq!(share.icon.to_string(), snip_win::share::GLYPH);
                    assert_eq!(share.state == ControlState::Disabled, !loaded);
                    if external {
                        assert_eq!(
                            button(ControlId::ClipFolder).unwrap().tooltip,
                            "Open folder"
                        );
                    }
                }
            }
        }
    }

    /// Synthetic silence and a counter pattern. No HWND, input, clipboard,
    /// share target or recording device.
    #[test]
    #[ignore = "media: needs the GPU's video engine"]
    fn external_clip_plays_trims_copies_and_exports_without_altering_source() {
        use snip_media::{GifOptions, GraphicsDevice, inspect, write_pattern_clip};
        use snip_win::transfer_file::{ExternalClip, Snapshot};
        let files = TestDir::new("external-video");
        let dir = std::path::absolute(files.as_ref()).unwrap();
        let path = dir.join("Fête 画像.MP4");
        let device = GraphicsDevice::new().unwrap();
        write_pattern_clip(&path, Size { w: 960, h: 540 }, 30, 60, &device).unwrap();
        let original = std::fs::read(&path).unwrap();
        let lock = ExternalClip::open(&path).unwrap();
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        assert!(std::fs::File::options().write(true).open(&path).is_err());
        let mut player = play_file(&path, device.device()).unwrap();
        player.set_muted(true);
        player.set_volume(0.25);
        let deadline = Instant::now() + Duration::from_secs(10);
        let first = loop {
            if let Some(frame) = player.frame() {
                break frame.clone();
            }
            assert!(Instant::now() < deadline, "no decoded frame");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(
            snip_media::texture_counter(device.device(), &first),
            Some(0)
        );
        drop(player);
        let source = inspect(&path).unwrap();
        assert!(source.has_audio);
        assert_eq!(source.frames, 60);
        let copied = copy_to_clipboard(path.clone(), |paths| {
            assert_eq!(paths, std::slice::from_ref(&path));
            Ok(())
        });
        assert!(matches!(copied, Done::Copied(Ok(()))));
        let copy = dir.join("saved elsewhere.mp4");
        assert!(copy_clip(&path, &copy, true, &|| false, &|| {}));
        assert_eq!(std::fs::read(&copy).unwrap(), original);
        let alias = dir.join("another name.mp4");
        std::fs::hard_link(&path, &alias).unwrap();
        assert!(!copy_clip(&path, &path, true, &|| false, &|| {}));
        assert!(!copy_clip(&path, &alias, true, &|| false, &|| {}));
        assert!(!separate_destination(&path, &alias));
        assert!(separate_destination(&path, &copy));
        assert_eq!(std::fs::read(&alias).unwrap(), original);
        let snapshot = Snapshot::clip(&dir, &path, &|| false).unwrap();
        assert_eq!(std::fs::read(snapshot.path()).unwrap(), original);
        drop(snapshot);
        let range = TrimRange { first: 5, last: 44 };
        let cancelled = AtomicBool::new(false);
        let out = dir.join("a trim.mp4");
        let stop = AtomicBool::new(true);
        assert!(matches!(
            trimming::write_trim(&path, range, &stop, &|_| {}, Some(&out)),
            Err(MediaError::Cancelled)
        ));
        assert!(!out.exists());
        trimming::write_trim(&path, range, &cancelled, &|_| {}, Some(&out))
            .unwrap()
            .keep();
        let trimmed = inspect(&out).unwrap();
        assert!(trimmed.has_audio);
        assert_eq!(trimmed.frames, 40);
        let gif = dir.join("export.gif");
        snip_media::export_gif(&path, Some(range), GifOptions::default(), &gif, |_| true).unwrap();
        assert!(std::fs::read(&gif).unwrap().starts_with(b"GIF"));
        assert!(trimming::write_trim(&path, range, &cancelled, &|_| {}, Some(&path)).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        drop(lock);
    }

    /// A clip window for `clip` that never shows.
    fn hidden_window(clip: &Path) -> ClipWindow {
        let renderer = Renderer::new(snip_render::Backend::Software).unwrap();
        ClipWindow::make(Rc::new(renderer), clip.to_owned(), Arc::new(|| {})).unwrap()
    }

    /// The play mark fading paints as it did through an unbounded layer: its layer, made no
    /// larger than the disc and its edge, loses none of it, at fractional centres and
    /// scales too.
    #[test]
    fn a_fading_play_mark_paints_as_through_an_unbounded_layer() {
        let Ok(r) = Renderer::new(snip_render::Backend::Software) else {
            panic!("no software renderer");
        };
        let paint = |f: &dyn Fn(&mut Painter<'_>)| {
            let Ok(mut t) = r.offscreen(Size { w: 160, h: 120 }) else {
                panic!("no target");
            };
            let Ok(mut p) = t.begin() else {
                panic!("no painter");
            };
            p.clear([0x40, 0x80, 0x20, 0xff]);
            f(&mut p);
            assert!(p.finish().is_ok());
            let Ok(b) = t.read_back() else {
                panic!("no read back");
            };
            b
        };
        for (c, radius, glyph) in [
            (PointF { x: 80.0, y: 60.0 }, 24.0, 10.0),
            (PointF { x: 70.5, y: 55.5 }, 36.5, 30.0),
            (PointF { x: 48.0, y: 47.5 }, 47.0, 40.0),
        ] {
            for opacity in [0.3, 1.0] {
                let bounded = paint(&|p| paint_play_mark(p, c, radius, glyph, opacity));
                let whole = paint(&|p| {
                    p.opacity(opacity, |p| paint_play_mark_opaque(p, c, radius, glyph));
                });
                assert!(bounded == whole, "{c:?} r {radius} at {opacity}");
            }
        }
    }

    #[test]
    fn dirty_areas_are_clipped_and_a_bridge_merges_both_sides() {
        let area = |left, right| Rect {
            left,
            top: 0,
            right,
            bottom: 10,
        };
        let client = area(0, 100);
        let mut parts = vec![
            area(-20, -1),
            area(-5, 15),
            area(30, 45),
            area(90, 110),
            area(14, 31),
        ];
        merge(&mut parts, &client);
        assert_eq!(parts, [area(90, 100), area(0, 45)]);
        merge(&mut parts, &area(50, 80));
        assert!(parts.is_empty());
    }

    /// A window shown at the Stop on the stand-in: alone until the player's first frame,
    /// under it while that fades in from nothing (so its first painted frame is the
    /// stand-in's picture), gone once it is in whole; with animations off, swapped at once.
    #[test]
    fn the_stand_in_gives_way_to_the_player_s_first_frame_unseen() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let awaited = FirstImage::Awaited;
        assert!(stand_in_shows(false, awaited.opacity(t0, true)));
        let fading = FirstImage::Since(t0);
        assert_eq!(fading.opacity(t0, true), 0.0);
        assert!(stand_in_shows(true, fading.opacity(t0, true)));
        assert!(stand_in_shows(true, fading.opacity(at(100), true)));
        assert!(!stand_in_shows(true, fading.opacity(at(167), true)));
        assert!(!stand_in_shows(true, fading.opacity(t0, false)));
    }

    /// Play pressed before the clip can play starts it once the player is there; a second
    /// press takes it back; a player opened again after a graphics reset keeps its own state.
    #[test]
    fn a_play_pressed_before_the_clip_is_ready_plays_it_once_it_is() {
        let mut queued = false;
        assert!(!opens_playing(None, queued), "opens paused");
        queued = !queued;
        assert!(opens_playing(None, queued), "one press: it plays");
        queued = !queued;
        assert!(!opens_playing(None, queued), "a second press takes it back");
        let paused = Resume {
            frame: 3,
            playing: false,
        };
        assert!(!opens_playing(Some(paused), true));
    }

    #[test]
    fn a_scrub_seeks_to_the_release_point_even_without_a_last_move() {
        let window = hidden_window(Path::new("no-such-clip.mp4"));
        let mut s = window.state.borrow_mut();
        s.frames = 600;
        s.relayout();
        for (x, expected) in [
            (s.layout.timeline.right + 4, 599),
            (s.layout.timeline.left - 4, 0),
        ] {
            s.scrubbing = Some(false);
            s.left_up(Point { x, y: 0 }, Instant::now());
            assert_eq!(s.position, expected);
            assert!(s.scrubbing.is_none());
        }
    }

    #[test]
    fn clicking_the_first_picture_queues_play_while_the_clip_opens() {
        let window = hidden_window(Path::new("no-such-clip.mp4"));
        let mut s = window.state.borrow_mut();
        let now = Instant::now();
        let plate = s.layout.plate;
        let centre = Point {
            x: (plate.left + plate.right) / 2,
            y: (plate.top + plate.bottom) / 2,
        };
        s.loading = true;
        s.left_down(centre, now);
        assert!(!s.play_queued, "empty plate");
        s.video = Size { w: 48, h: 96 };
        s.stand_in = Some(s.renderer.image(&Bitmap::new(s.video)).unwrap());
        s.not_ready = true;
        s.left_down(
            Point {
                x: plate.left,
                ..centre
            },
            now,
        );
        assert!(!s.play_queued, "letterbox");
        s.left_down(centre, now);
        assert!(s.play_queued && s.bar_state.playing);
        s.left_down(centre, now);
        assert!(!s.play_queued && !s.bar_state.playing);
    }

    /// The open's trace counts frames and the longest gap, and reports once, at its end.
    #[test]
    fn the_open_trace_reports_its_longest_gap_once() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut t = OpenTrace::default();
        assert_eq!(t.frame(t0), None, "not started");
        t.start(t0);
        assert_eq!(t.frame(at(4)), None);
        assert_eq!(t.frame(at(60)), None);
        assert_eq!(
            t.frame(at(500)),
            Some((3, Duration::from_millis(440))),
            "frames and the longest gap"
        );
        assert!(!t.running());
        assert_eq!(t.frame(at(504)), None);
    }

    /// After a slow open the first frame fades in evenly over 167 ms; a window shown
    /// with its frame, or with animations off, shows it at once.
    #[test]
    fn a_first_frame_after_the_empty_plate_fades_in() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let fading = FirstImage::Since(t0);
        assert_eq!(fading.opacity(t0, true), 0.0);
        let mid = fading.opacity(at(40), true);
        assert_eq!(
            mid,
            Duration::from_millis(40).as_secs_f32() / FAST_EASE.as_secs_f32()
        );
        assert!(fading.running(at(166), true));
        assert_eq!(fading.opacity(at(167), true), 1.0);
        assert!(!fading.running(at(167), true));
        assert_eq!(fading.opacity(t0, false), 1.0);
        assert!(!fading.running(t0, false));
        assert_eq!(FirstImage::Settled.opacity(t0, true), 1.0);
        assert_eq!(FirstImage::Awaited.opacity(t0, true), 1.0);
    }

    #[test]
    fn clip_title_names_facet() {
        assert_eq!(
            clip_title(Path::new(
                r"C:\Users\u\Videos\Screen Recordings\Screen Recording 2026-12-02 143005.mp4"
            )),
            "Screen Recording 2026-12-02 143005.mp4 - Facet"
        );
    }

    /// The volume flyout halfway through its fade out: half faded, its slide on its way back
    /// but under a fifth of it (the slide leaves on accelerate, the fade evenly over 83 ms).
    #[test]
    fn a_closing_flyout_fades_evenly_and_slides_on_accelerate() {
        let now = Instant::now();
        let mut p = settled_presence(FLYOUT, true, now);
        p.set(false, now);
        let mut m = Motion::SETTLED;
        set_flyout_motion(&mut m, &p, now + snip_render::MOVING_FADE / 2);
        let (opacity, slide) = (m.flyout_reveal.unwrap(), m.flyout_slide.unwrap());
        assert!((opacity - 0.5).abs() < 0.01, "{opacity}");
        assert!(slide < 1.0 && 1.0 - slide < 0.2, "{slide}");
        // Gone: nothing painted.
        set_flyout_motion(&mut m, &p, now + snip_render::MOVING_FADE);
        assert_eq!((m.flyout_reveal, m.flyout_slide), (Some(0.0), Some(0.0)));
    }

    /// The volume flyout and the GIF panel open on whole pixels (as `opening_above` draws
    /// them) without a late last step: at 240 Hz the refreshes at which they show somewhere
    /// new come at most two apart at the end, in place within 12 refreshes (eased all the
    /// way in, the last came 6 to 9 after the one before, at refresh 25 to 30). Opened again
    /// while closing, the flyout lands from where it got to.
    #[test]
    fn an_opening_flyout_lands_on_whole_pixels_without_a_late_last_step() {
        let frame = Duration::from_nanos(1_000_000_000 / 240);
        let slide_at = |f: &SlideFlyout, at: Instant| {
            let mut m = Motion::SETTLED;
            f.set_motion(&mut m, at);
            m.flyout_slide
        };
        for scale in [100, 125, 150, 200, 250] {
            let px = dip_to_px(snip_render::FLYOUT_SLIDE_DIP, scale) as f32;
            let t0 = Instant::now();
            let mut f = SlideFlyout::new(true);
            f.set(true, t0);
            let mut shown = None;
            let mut steps = Vec::new();
            for n in 0..60u32 {
                let dy = slide_at(&f, t0 + frame * n).map_or(0.0, |s| ((1.0 - s) * px).round());
                if shown != Some(dy) {
                    steps.push(n);
                    shown = Some(dy);
                }
            }
            let gaps: Vec<u32> = steps.windows(2).map(|w| w[1] - w[0]).collect();
            assert!(
                gaps.len() >= 2
                    && gaps[gaps.len() - 2..].iter().all(|g| *g <= 2)
                    && steps.last().is_some_and(|n| *n < 12),
                "{scale} %: steps at {steps:?}"
            );
        }
        let t0 = Instant::now();
        let mut f = SlideFlyout::new(true);
        f.set(true, t0);
        let out = t0 + Duration::from_millis(400);
        f.set(false, out);
        let back = out + snip_render::MOVING_FADE / 2;
        let before = slide_at(&f, back).unwrap();
        f.set(true, back);
        let after = slide_at(&f, back).unwrap();
        assert!((after - before).abs() < 1e-5, "{before} then {after}");
        assert_eq!(slide_at(&f, back + Duration::from_millis(60)), Some(1.0));
        assert!(
            f.running(back + Duration::from_millis(60)),
            "still fading in"
        );
    }

    /// A flyout closed half-way through its opening leaves from the slide it showed, at
    /// 60 and 240 Hz, whatever frame it turns at: no jump back to the slide's unlanded
    /// value (at frame 10 of 240 Hz it jumped 2.48 DIPs, 4 pixels at 150 %). Opened again
    /// half-way through its leave, it goes on from there too.
    #[test]
    fn a_flyout_turned_half_way_goes_on_from_the_slide_it_showed() {
        let slide_at = |f: &SlideFlyout, at: Instant| {
            let mut m = Motion::SETTLED;
            f.set_motion(&mut m, at);
            m.flyout_slide.unwrap_or(1.0)
        };
        for hz in [60u64, 240] {
            let frame = Duration::from_nanos(1_000_000_000 / hz);
            for turn in [1u32, 2, 4, 10] {
                let t0 = Instant::now();
                let mut f = SlideFlyout::new(true);
                f.set(true, t0);
                let at = t0 + frame * turn;
                let before = slide_at(&f, at);
                f.set(false, at);
                let after = slide_at(&f, at);
                assert!(
                    (after - before).abs() < 1e-4,
                    "{hz} Hz, closed at frame {turn}: {before} then {after}"
                );
                // Each frame of the leave goes back, never forward, from there.
                let mut last = after;
                for n in 1..=12u32 {
                    let s = slide_at(&f, at + frame * n);
                    assert!(s <= last + 1e-6, "{hz} Hz frame {n}: {last} then {s}");
                    last = s;
                }
                let back = at + frame * 2;
                let before = slide_at(&f, back);
                f.set(true, back);
                let after = slide_at(&f, back);
                // A slide within a thousandth of its place is in place at once ([`Presence`]
                // asks for no frames for less than a hundredth of a DIP): nothing on the
                // whole pixels it is drawn at, 250 % included.
                assert!(
                    (after - before).abs() < 1e-3,
                    "{hz} Hz, reopened: {before} then {after}"
                );
                let px = |s: f32| {
                    ((1.0 - s) * dip_to_px(snip_render::FLYOUT_SLIDE_DIP, 250) as f32).round()
                };
                assert_eq!(px(after), px(before), "{hz} Hz, reopened on the screen");
            }
        }
    }

    /// Played, then paused: the player said frame 57 last, but the frame it made before the
    /// pause, 58, is the one on screen.
    #[test]
    fn a_step_after_a_pause_goes_from_the_frame_shown() {
        let span = (0, 599);
        assert_eq!(paused_playhead(57, Some(58), false), 58);
        assert_eq!(step_target(57, Some(58), false, 1, span), Some(59));
        assert_eq!(step_target(57, Some(58), false, -1, span), Some(57));
        // A seek on its way: from the frame sought, not the old picture.
        assert_eq!(paused_playhead(120, Some(58), true), 120);
        assert_eq!(step_target(120, Some(58), true, 1, span), Some(121));
        // Nothing shown yet, or at the end of the span.
        assert_eq!(step_target(0, None, true, 1, span), Some(1));
        assert_eq!(step_target(598, Some(599), false, 1, span), None);
        assert_eq!(step_target(1, Some(0), false, -1, span), None);
    }

    #[test]
    fn keys_map_to_actions() {
        use ClipAction::*;
        assert_eq!(clip_key(VK_SPACE.0, false, false), Some(PlayPause));
        assert_eq!(clip_key(VK_LEFT.0, false, false), Some(StepBack));
        assert_eq!(clip_key(VK_RIGHT.0, false, false), Some(StepForward));
        assert_eq!(clip_key(u16::from(b'M'), false, false), Some(Mute));
        assert_eq!(clip_key(u16::from(b'E'), true, false), Some(Trim));
        assert_eq!(clip_key(u16::from(b'G'), true, false), Some(Gif));
        assert_eq!(clip_key(u16::from(b'C'), true, false), Some(Copy));
        assert_eq!(clip_key(u16::from(b'S'), true, false), Some(SaveAs));
        assert_eq!(clip_key(VK_DELETE.0, false, false), Some(Delete));
        // Delete alone: not with Ctrl, and once when held down.
        assert_eq!(clip_key(VK_DELETE.0, true, false), None);
        assert_eq!(clip_key(VK_DELETE.0, false, true), None);
        // Without Ctrl the letters do nothing (but M), with it Space and the arrows nothing.
        assert_eq!(clip_key(u16::from(b'C'), false, false), None);
        assert_eq!(clip_key(u16::from(b'M'), true, false), None);
        assert_eq!(clip_key(VK_SPACE.0, true, false), None);
        // Held down, Space plays or pauses once, and the toggles toggle once; the arrows
        // step on.
        assert_eq!(clip_key(VK_SPACE.0, false, true), None);
        assert_eq!(clip_key(u16::from(b'M'), false, true), None);
        assert_eq!(clip_key(u16::from(b'S'), true, true), None);
        assert_eq!(clip_key(VK_RIGHT.0, false, true), Some(StepForward));
        assert_eq!(clip_key(VK_LEFT.0, false, true), Some(StepBack));
        // The bar's buttons ask for the same.
        assert_eq!(action_of(ControlId::ClipCopy), Some(Copy));
        assert_eq!(action_of(ControlId::ClipFolder), Some(OpenFolder));
        assert_eq!(action_of(ControlId::ClipShare), Some(Share));
        assert_eq!(action_of(ControlId::ClipDelete), Some(Delete));
        assert_eq!(action_of(ControlId::ClipMute), Some(Mute));
    }

    /// Delete lets the players go before the file moves (they hold it open), and says
    /// whether it reached the Recycle Bin; a failed move is reported, not retried, and
    /// nothing is deleted for good unasked.
    #[test]
    fn delete_releases_the_file_before_moving_it() {
        use std::cell::RefCell;
        struct Held<'a>(&'a RefCell<Vec<&'static str>>);
        impl Drop for Held<'_> {
            fn drop(&mut self) {
                self.0.borrow_mut().push("player released");
            }
        }
        let in_use = || RecycleError::Failed(WinError::new("recycle: delete", -1));
        for (moved, end) in [
            (Ok(()), DeleteEnd::Gone),
            (Err(in_use()), DeleteEnd::Failed),
            (Err(RecycleError::NoRecycleBin), DeleteEnd::NoRecycleBin),
        ] {
            let log = RefCell::new(Vec::new());
            let player = Held(&log);
            let recycle = |p: &Path| {
                assert_eq!(p, Path::new("D:/clips/Screen Recording 1.mp4"));
                log.borrow_mut().push("moved");
                moved
            };
            let got = delete_clip(
                Path::new("D:/clips/Screen Recording 1.mp4"),
                move || drop(player),
                &recycle,
                None,
            );
            assert_eq!(got, end);
            assert_eq!(*log.borrow(), ["player released", "moved"]);
        }
    }

    /// Where the Recycle Bin cannot take the clip, the window asks, its player still let
    /// go. Delete then removes the file and the window closes; Cancel removes nothing and
    /// opens the clip again, with no toast. A removal that fails says so as other failures
    /// do, and a later Delete in the same window removes without asking again.
    #[test]
    fn no_recycle_bin_asks_then_deletes_for_good_or_reopens() {
        use std::cell::RefCell;
        let clip = Path::new("D:/clips/Screen Recording 1.mp4");
        let log = RefCell::new(Vec::new());
        let recycle = |_: &Path| {
            log.borrow_mut().push("recycle");
            Err(RecycleError::NoRecycleBin)
        };
        let remove_ok = |p: &Path| {
            assert_eq!(p, clip);
            log.borrow_mut().push("removed");
            Ok(())
        };
        let remove_fails = |_: &Path| {
            log.borrow_mut().push("remove failed");
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
        };
        let release = || log.borrow_mut().push("player released");

        // First Delete: asks, nothing removed.
        let end = delete_clip(clip, release, &recycle, None);
        assert_eq!(delete_next(end), DeleteNext::Ask);
        assert_eq!(*log.borrow(), ["player released", "recycle"]);

        // Delete: removed, then the window closes.
        assert_eq!(answer_next(true), None);
        assert_eq!(
            delete_next(delete_for_good(clip, &remove_ok)),
            DeleteNext::Close
        );
        assert_eq!(*log.borrow(), ["player released", "recycle", "removed"]);

        // Cancel: nothing removed; the clip opens again, quietly.
        log.borrow_mut().clear();
        assert_eq!(
            answer_next(false),
            Some(DeleteNext::Reopen { toast: false })
        );
        assert!(log.borrow().is_empty());

        // A removal that fails: the window stays, with the toast.
        assert_eq!(
            delete_next(delete_for_good(clip, &remove_fails)),
            DeleteNext::Reopen { toast: true }
        );

        // Said Delete in this window already: the next Delete removes without asking.
        log.borrow_mut().clear();
        let end = delete_clip(clip, release, &recycle, Some(&remove_ok));
        assert_eq!(delete_next(end), DeleteNext::Close);
        assert_eq!(*log.borrow(), ["player released", "recycle", "removed"]);
    }

    /// A temporary clip (auto-save off) offers no folder and no Delete, by button or by the
    /// Delete key; the rest it offers as a saved clip does.
    #[test]
    fn a_temporary_clip_offers_no_folder_and_no_delete() {
        use ClipAction::*;
        let delete = clip_key(VK_DELETE.0, false, false).unwrap();
        assert!(!offered(delete, true));
        assert!(offered(delete, false));
        assert!(!offered(OpenFolder, true));
        assert!(offered(OpenFolder, false));
        for a in [PlayPause, Trim, Gif, Copy, SaveAs, Share] {
            assert!(offered(a, true), "{a:?}");
        }
    }

    #[test]
    fn layout_keeps_the_video_aspect_and_stacks_the_rows() {
        let client = Size { w: 1400, h: 700 };
        let l = clip_layout(client, 100);
        assert_eq!(l.bar.bottom, 700 - 8);
        assert_eq!(l.bar.top, l.bar.bottom - 44);
        assert_eq!(l.timeline.bottom, l.bar.top);
        assert!(l.plate.bottom <= l.timeline.top);
        assert_eq!((l.plate.left, l.plate.top, l.plate.right), (16, 16, 1384));
        // 16:9 in a wider plate: full height, centred across.
        let v = fit_video(l.plate, Size { w: 1920, h: 1080 });
        assert_eq!(v.height(), l.plate.height());
        let mid = (l.plate.left + l.plate.right) / 2;
        assert!(((v.left + v.right) / 2 - mid).abs() <= 1);
        // A window for a 4K video on a 1080p work area fits it; a small one grows to the
        // least size.
        let c = client_for(Size { w: 3840, h: 2160 }, Size { w: 1920, h: 1040 }, 100);
        assert!(c.w <= 1536 && c.h <= 832 + 1, "{c:?}");
        let small = client_for(Size { w: 200, h: 100 }, Size { w: 1920, h: 1040 }, 100);
        assert_eq!((small.w, small.h), (640, 340));
    }

    /// The bar cross-fade fed only on change still fades out what showed last: the bar
    /// and state of the paint before trim mode came, not those when it was first fed.
    #[test]
    fn the_bar_cross_fade_fades_out_the_last_bar_fed() {
        let l = clip_layout(Size { w: 1000, h: 640 }, 100);
        let t0 = Instant::now();
        let mut state = bar_state();
        let mut fed = Rc::new((clip_bar(l.bar, 100, &state), state.clone()));
        let mut swap = Appearing::new(BLEND, true, |a: &BarPair, b| a.1.trimming == b.1.trimming);
        swap.show_at_once(&fed);
        let first = Rc::clone(&fed);
        let bar = clip_bar(l.bar, 100, &state);
        feed_bar_swap(&mut swap, &mut fed, &bar, &state, t0);
        assert!(Rc::ptr_eq(&fed, &first), "nothing changed: nothing copied");
        state.position_ms = 7_000;
        state.playing = true;
        let last = clip_bar(l.bar, 100, &state);
        feed_bar_swap(&mut swap, &mut fed, &last, &state, t0);
        let before = state.clone();
        state.trimming = true;
        let trim = clip_bar(l.bar, 100, &state);
        feed_bar_swap(&mut swap, &mut fed, &trim, &state, t0);
        let Some((ghost, _)) = swap.ghost(t0 + Duration::from_millis(1)) else {
            panic!("the clip bar fades out");
        };
        assert!(ghost.0 == last && ghost.1 == before);
        assert!(fed.0 == trim && fed.1 == state);
    }

    fn bar_state() -> ClipBarState {
        ClipBarState {
            playing: false,
            muted: false,
            volume: 1.0,
            position_ms: 0,
            duration_ms: 42_000,
            trimming: false,
            busy: None,
            kept_ms: 0,
            kept_frames: 0,
            temporary: false,
        }
    }

    /// Tab goes from the timeline's thumb along the clip bar, left to right, and round;
    /// Shift+Tab back. While the clip is prepared, Copy and Save as are skipped (disabled),
    /// and with no clip loaded the timeline too.
    #[test]
    fn tab_moves_the_focus_through_the_timeline_and_the_bar() {
        use ControlId::*;
        let l = clip_layout(Size { w: 1000, h: 640 }, 100);
        let mut bar = clip_bar(l.bar, 100, &bar_state());
        let walk = |bar: &Bar, timeline: bool, backwards: bool| {
            let mut at = None;
            let mut seen = Vec::new();
            for _ in 0..11 {
                let lead: &[ControlId] = if timeline { &[ClipTimeline] } else { &[] };
                at = next_clip_focus(bar, lead, at, backwards);
                seen.push(at.unwrap_or(Close));
            }
            seen
        };
        assert_eq!(
            walk(&bar, true, false),
            [
                ClipTimeline,
                ClipPlay,
                ClipVolume,
                ClipTrim,
                ClipGif,
                ClipCopy,
                ClipSaveAs,
                ClipShare,
                ClipFolder,
                ClipDelete,
                ClipTimeline
            ]
        );
        assert_eq!(
            walk(&bar, true, true),
            [
                ClipDelete,
                ClipFolder,
                ClipShare,
                ClipSaveAs,
                ClipCopy,
                ClipGif,
                ClipTrim,
                ClipVolume,
                ClipPlay,
                ClipTimeline,
                ClipDelete
            ]
        );
        // Delete waits too, as the window holds it while the clip is prepared.
        hold_while_preparing(&mut bar, true);
        hold_delete(&mut bar, true);
        assert_eq!(
            walk(&bar, false, false)[..6],
            [
                ClipPlay, ClipVolume, ClipTrim, ClipGif, ClipFolder, ClipPlay
            ]
        );
        hold_while_preparing(&mut bar, false);
        hold_delete(&mut bar, false);
        assert!(bar.controls.iter().all(|c| c.state == ControlState::Normal));
    }

    /// The timeline's tooltip: the time to the hundredth, centred over the pointer, its
    /// bottom 6 DIP above the timeline's row; held to the track's ends and inside the work
    /// area.
    #[test]
    fn the_timeline_tooltip_shows_the_time_under_the_pointer() {
        assert_eq!(timeline_time(18_400), "0:18.40");
        assert_eq!(timeline_time(7_009), "0:07.00");
        assert_eq!(timeline_time(3_723_075), "1:02:03.07");
        // Frame 1104 of a 60 fps clip, as the window works it out.
        let ms = snip_media::time_of(1104, 60) / (TICKS_PER_SECOND / 1000);
        assert_eq!(timeline_time(u64::try_from(ms).unwrap_or(0)), "0:18.40");

        let screen = Rect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        for scale in [100u32, 150] {
            let l = clip_layout(Size { w: 1200, h: 760 }, scale);
            let row = l.timeline;
            let t = timeline_tooltip(row, 500, 18_400, scale, screen);
            assert_eq!(t.text, "0:18.40");
            assert!(((t.rect.left + t.rect.right) / 2 - 500).abs() <= 1, "{t:?}");
            assert_eq!(t.rect.bottom, row.top - dip_to_px(6.0, scale), "{t:?}");
            assert_eq!(t.rect.height(), dip_to_px(32.0, scale) as u32);
            // Past the track's end: over the end.
            let end = timeline_tooltip(row, row.right + 40, 42_000, scale, screen);
            assert!(((end.rect.left + end.rect.right) / 2 - row.right).abs() <= 1);
            // Near the screen's edge: kept inside it.
            let edge = Rect {
                left: 0,
                top: 0,
                right: row.right + 4,
                bottom: 1040,
            };
            let kept = timeline_tooltip(row, row.right, 42_000, scale, edge);
            assert!(
                kept.rect.right <= edge.right && kept.rect.left >= 0,
                "{kept:?}"
            );
        }
    }

    /// Enter applies and Esc cancels, only in trim mode and only once per press; Ctrl with
    /// them, or any other key, is not trim mode's. The Apply and Cancel buttons ask for
    /// the same.
    #[test]
    fn trim_mode_keys() {
        use ClipAction::*;
        assert_eq!(trim_key(VK_RETURN.0, false, true, false), Some(TrimApply));
        assert_eq!(trim_key(VK_ESCAPE.0, false, true, false), Some(TrimCancel));
        // Outside trim mode, neither.
        assert_eq!(trim_key(VK_RETURN.0, false, false, false), None);
        assert_eq!(trim_key(VK_ESCAPE.0, false, false, false), None);
        // Held down, once; with Ctrl, not trim mode's.
        assert_eq!(trim_key(VK_RETURN.0, false, true, true), None);
        assert_eq!(trim_key(VK_ESCAPE.0, false, true, true), None);
        assert_eq!(trim_key(VK_RETURN.0, true, true, false), None);
        // Other keys are the clip's.
        assert_eq!(trim_key(VK_SPACE.0, false, true, false), None);
        assert_eq!(trim_key(u16::from(b'E'), true, true, false), None);
        assert_eq!(action_of(ControlId::TrimApply), Some(TrimApply));
        assert_eq!(action_of(ControlId::TrimCancel), Some(TrimCancel));
    }

    /// The handles never cross, keep at least half a second (what a trim takes) and stay
    /// inside the clip; each moves only its own end.
    #[test]
    fn trim_handles_are_clamped() {
        use ControlId::{TrimEnd, TrimStart};
        assert_eq!(min_kept_frames(60), 30);
        assert_eq!(min_kept_frames(30), 15);
        for fps in [24u8, 25, 29, 30, 50, 59, 60] {
            let k = min_kept_frames(fps);
            // From any first frame, k frames last half a second, k - 1 do not.
            for first in [0u64, 1, 7, 454] {
                let span =
                    |n: u64| snip_media::time_of(first + n, fps) - snip_media::time_of(first, fps);
                assert!(span(k) >= snip_media::TOO_SHORT, "{fps} fps from {first}");
                assert!(
                    span(k - 1) < snip_media::TOO_SHORT,
                    "{fps} fps from {first}"
                );
            }
        }
        let r = |first, last| TrimRange { first, last };
        let whole = r(0, 599);
        assert_eq!(drag_trim(whole, TrimStart, 137, 600, 30), r(137, 599));
        assert_eq!(drag_trim(whole, TrimEnd, 300, 600, 30), r(0, 300));
        // Past the other handle: held half a second before it.
        assert_eq!(drag_trim(r(100, 200), TrimStart, 190, 600, 30), r(171, 200));
        assert_eq!(drag_trim(r(100, 200), TrimEnd, 20, 600, 30), r(100, 129));
        // Past the clip's ends.
        assert_eq!(drag_trim(r(100, 200), TrimEnd, 9_000, 600, 30), r(100, 599));
        // A clip shorter than half a second: whole, the handles at its ends.
        assert_eq!(drag_trim(r(0, 19), TrimStart, 5, 20, 30), r(0, 19));
        assert_eq!(drag_trim(r(0, 19), TrimEnd, 5, 20, 30), r(0, 19));
        // Not a handle: nothing moves.
        assert_eq!(drag_trim(whole, ControlId::ClipPlay, 5, 600, 30), whole);
    }

    /// The readouts and the bar read the timeline's frames to the millisecond (for example
    /// frames 454 to 1613 at 60 fps).
    #[test]
    fn trim_readouts_read_the_frames() {
        let range = TrimRange {
            first: 454,
            last: 1613,
        };
        assert_eq!(
            trim_readouts(range, 60),
            [
                ("0:07.567".to_owned(), "frame 454".to_owned()),
                ("0:26.883".to_owned(), "frame 1613".to_owned())
            ]
        );
        assert_eq!(kept_of(range, 60), (19_333, 1160));
        assert_eq!(exact_ms(933, 60), 15_550);
        // The strip's twelve frames: the middle of each twelfth.
        let f = strip_frames(2520);
        assert_eq!((f[0], f[11]), (105, 2415));
        assert!(f.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(strip_frames(5), [0, 0, 1, 1, 1, 2, 2, 3, 3, 3, 4, 4]);
    }

    /// Trim mode's layout: the strip (60 DIP) under room for its readouts, inset by a
    /// handle's width, the bar where it was; the plate gives way. On the way in or out
    /// (`k` between 0 and 1) every part lies between the two, moving one way only.
    #[test]
    fn trim_mode_layout_makes_room_for_the_strip() {
        let client = Size { w: 1000, h: 700 };
        for scale in [100u32, 150] {
            let px = |dip: f32| dip_to_px(dip, scale);
            let plain = clip_layout(client, scale);
            let trim = clip_layout_for(client, scale, 1.0);
            assert_eq!(trim.bar, plain.bar);
            assert_eq!(trim.timeline.height(), px(60.0) as u32);
            assert_eq!(trim.timeline.bottom, trim.bar.top - px(8.0));
            assert_eq!(trim.timeline.left, px(16.0) + px(14.0));
            assert_eq!(trim.plate.bottom, trim.timeline.top - px(36.0));
            assert_eq!(clip_layout_for(client, scale, 0.0), plain);
            // Halfway: the strip 42 DIP high, the plate between its two places.
            let mid = clip_layout_for(client, scale, 0.5);
            assert_eq!(mid.timeline.height(), px(42.0) as u32);
            assert!(trim.plate.bottom < mid.plate.bottom && mid.plate.bottom < plain.plate.bottom);
            let mut last = plain;
            for i in 1..=20 {
                let l = clip_layout_for(client, scale, i as f32 / 20.0);
                assert!(l.plate.bottom <= last.plate.bottom, "{i}");
                assert!(l.timeline.top <= last.timeline.top, "{i}");
                assert!(l.timeline.height() >= last.timeline.height(), "{i}");
                assert!(l.timeline.left >= last.timeline.left, "{i}");
                assert_eq!(l.bar, plain.bar);
                last = l;
            }
            assert_eq!(last, trim);
        }
    }

    /// The strip comes in over 167 ms on the flyouts' decelerate and goes over 167 ms on
    /// their slide's accelerate; with animations off, at once.
    #[test]
    fn trim_mode_comes_and_goes_with_the_flyouts_motion() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut p = Presence::new(UNFOLD, true);
        assert_eq!(trim_progress(&p, t0), 0.0);
        p.set(true, t0);
        assert_eq!(trim_progress(&p, t0), 0.0);
        let mid = trim_progress(&p, at(83));
        // Decelerate: more than half the way at half the time.
        assert!(mid > 0.5 && mid < 1.0, "{mid}");
        assert_eq!(trim_progress(&p, at(167)), 1.0);
        p.set(false, at(300));
        let out = trim_progress(&p, at(383));
        // Accelerate: less than half the way back at half the time.
        assert!(out > 0.5 && out < 1.0, "{out}");
        assert_eq!(trim_progress(&p, at(467)), 0.0);
        // Frame by frame at 60 and 240 Hz it folds back the whole way: no step larger than
        // the curve's own last ones, none left out at the end.
        for hz in [60u64, 240] {
            let frame = Duration::from_nanos(1_000_000_000 / hz);
            for n in 0..=hz as u32 / 5 {
                let e = frame * n;
                let t = (e.as_secs_f32() / 0.167).min(1.0);
                let k = trim_progress(&p, at(300) + e);
                let want = 1.0 - snip_render::accelerate(t);
                assert!((k - want).abs() < 2e-3, "{hz} Hz {n}: {k}, not {want}");
            }
        }
        let mut off = Presence::new(UNFOLD, false);
        off.set(true, t0);
        assert_eq!(trim_progress(&off, t0), 1.0);
        off.set(false, t0);
        assert_eq!(trim_progress(&off, t0), 0.0);
    }

    /// The trimmed copy goes beside the original, " (trimmed)" before the extension, " (2)"
    /// after it when that name is taken.
    #[test]
    fn the_trimmed_copy_is_named_beside_the_original() {
        let dir = Path::new(r"D:\clips");
        let original = dir.join("Screen Recording 2026-12-02 143005.mp4");
        assert_eq!(
            trimmed_path_with(&original, |_| false),
            dir.join("Screen Recording 2026-12-02 143005 (trimmed).mp4")
        );
        let taken = dir.join("Screen Recording 2026-12-02 143005 (trimmed).mp4");
        assert_eq!(
            trimmed_path_with(&original, |p| p == taken),
            dir.join("Screen Recording 2026-12-02 143005 (trimmed) (2).mp4")
        );
        assert_eq!(trimming_text(40), "Trimming 40%");
    }

    /// While a trim runs the handles are locked: a drag (mouse or keys) moves nothing, so
    /// what shows is the range being written.
    #[test]
    fn handles_do_not_move_while_a_trim_runs() {
        use ControlId::TrimStart;
        let r = TrimRange {
            first: 100,
            last: 400,
        };
        assert_eq!(
            handle_target(r, false, TrimStart, 137, 600, 30),
            Some(TrimRange {
                first: 137,
                last: 400
            })
        );
        assert_eq!(handle_target(r, true, TrimStart, 137, 600, 30), None);
    }

    /// The timeline's tooltip names the frame a click there seeks to: in trim mode, held
    /// inside the kept part.
    #[test]
    fn the_timeline_tooltip_stays_inside_the_kept_part() {
        let t = timeline_bar(
            Rect {
                left: 0,
                top: 0,
                right: 599,
                bottom: 60,
            },
            600,
            200,
            Some((100, 400)),
        );
        assert_eq!(seek_frame_at(&t, 50, 600, (100, 400)), 100);
        assert_eq!(seek_frame_at(&t, 250, 600, (100, 400)), 250);
        assert_eq!(seek_frame_at(&t, 590, 600, (100, 400)), 400);
        assert_eq!(seek_frame_at(&t, 590, 600, (0, 599)), 590);
    }

    /// The trimmed copy never takes the place of a file that appeared under its name
    /// meanwhile: it takes the next number.
    #[test]
    fn the_trimmed_copy_never_replaces_a_file() {
        let dir = TestDir::new("place");
        let original = dir.join("clip.mp4");
        let taken = dir.join("clip (trimmed).mp4");
        let temp = dir.join("~clip (trimmed).mp4.trim");
        let ok = std::fs::write(&original, b"original").is_ok()
            && std::fs::write(&taken, b"another window's copy").is_ok()
            && std::fs::write(&temp, b"this copy").is_ok();
        assert!(ok);
        // The name was free when it was looked at: it is not by the time the copy moves.
        let placed = place_trimmed(&temp, &original, |_| false);
        let read = |p: &Path| std::fs::read(p).unwrap_or_default();
        let result = (
            placed.as_ref().ok().cloned(),
            read(&taken),
            read(&dir.join("clip (trimmed) (2).mp4")),
            temp.exists(),
        );
        assert_eq!(
            result,
            (
                Some(dir.join("clip (trimmed) (2).mp4")),
                b"another window's copy".to_vec(),
                b"this copy".to_vec(),
                false
            )
        );
    }

    /// A trim's result: a copy that finished as it was cancelled, or that no window is
    /// left to show (closed meanwhile), is removed; else it is reported.
    #[test]
    fn a_finished_copy_no_one_shows_is_removed() {
        let dir = TestDir::new("report");
        let copy = |n: u32| {
            let p = dir.join(format!("c{n} (trimmed).mp4"));
            let _ = std::fs::write(&p, b"copy");
            p
        };
        let (shown, gone, cancelled) = (copy(1), copy(2), copy(3));
        let no = AtomicBool::new(false);
        let yes = AtomicBool::new(true);
        let (tx, rx) = mpsc::channel();
        report_trim(Ok(PendingTrim::new(shown.clone()).unwrap()), &no, 1, &tx);
        let Ok(Done::Trimmed(1, TrimEnd::Saved(result))) = rx.try_recv() else {
            panic!("a saved copy must be offered");
        };
        assert_eq!(result.keep(), shown);
        report_trim(
            Ok(PendingTrim::new(cancelled.clone()).unwrap()),
            &yes,
            3,
            &tx,
        );
        assert!(matches!(
            rx.try_recv(),
            Ok(Done::Trimmed(3, TrimEnd::Cancelled))
        ));
        drop(rx);
        report_trim(Ok(PendingTrim::new(gone.clone()).unwrap()), &no, 2, &tx);
        let exist = [shown.exists(), gone.exists(), cancelled.exists()];
        assert_eq!(exist, [true, false, false]);
    }

    #[test]
    fn a_clip_is_held_until_its_player_or_the_remux_has_it() {
        let dir = TestDir::new("load-held");
        let (path, moved) = (dir.join("clip.mp4"), dir.join("moved.mp4"));
        std::fs::write(&path, b"clip").unwrap();
        let held = || {
            use std::os::windows::fs::OpenOptionsExt;
            let clip = std::fs::File::options()
                .read(true)
                .share_mode(3)
                .open(&path);
            Some(clip.unwrap())
        };
        load_held(held(), &|| unreachable!("a plain clip"), |_| {
            assert!(std::fs::rename(&path, &moved).is_err());
        });
        load_held(held(), &|| {}, |remuxing| {
            assert!(std::fs::rename(&path, &moved).is_err());
            remuxing();
            std::fs::rename(&path, &moved).unwrap();
        });
    }

    /// The send can succeed just before the user closes the clip window.
    #[test]
    fn closing_with_an_unread_trim_result_removes_only_that_copy() {
        let dir = TestDir::new("closed-after-trim");
        for replace in [false, true] {
            let path = dir.join(format!("pending-{replace}.mp4"));
            std::fs::write(&path, b"copy").unwrap();
            let mut copy = PendingTrim::new(path.clone()).unwrap();
            let (done, removed) = mpsc::channel();
            copy.cleaned = Some(done);
            let (tx, rx) = mpsc::channel();
            let cancel = AtomicBool::new(false);
            let moved = dir.join("moved.mp4");
            if replace {
                std::fs::rename(&path, &moved).unwrap();
                std::fs::write(&path, b"mine").unwrap();
            }
            report_trim(Ok(copy), &cancel, 1, &tx);
            assert!(path.exists());
            if replace {
                assert!(matches!(
                    rx.try_recv(),
                    Ok(Done::Trimmed(1, TrimEnd::Failed))
                ));
            } else {
                // A queued result keeps the name until the window accepts or drops it.
                assert_eq!(
                    std::fs::rename(&path, &moved).unwrap_err().raw_os_error(),
                    Some(32)
                );
            }
            cancel.store(true, Ordering::Relaxed);
            drop(rx);
            // The sender is dropped with the worker, after its file handle.
            assert_eq!(
                removed.recv_timeout(Duration::from_secs(5)),
                Err(mpsc::RecvTimeoutError::Disconnected)
            );
            if replace {
                assert_eq!(std::fs::read(path).unwrap(), b"mine");
                assert_eq!(std::fs::read(moved).unwrap(), b"copy");
            } else {
                assert!(!path.exists());
            }
        }
    }

    #[test]
    fn accepting_a_trim_never_publishes_a_replacement() {
        let dir = TestDir::new("accept-replaced-trim");
        let source = dir.join("clip.mp4");
        let stage = dir.join("stage.mp4");
        let placed = dir.join("clip (trimmed).mp4");
        let moved = dir.join("kept.mp4");
        std::fs::write(&source, b"source").unwrap();
        std::fs::write(&stage, b"the trim").unwrap();
        let copy = PendingTrim::new(stage).unwrap().place(&source).unwrap();
        let (tx, rx) = mpsc::channel();
        report_trim(Ok(copy), &AtomicBool::new(false), 1, &tx);
        match std::fs::rename(&placed, &moved) {
            Ok(()) => std::fs::write(&placed, b"a later file").unwrap(),
            Err(e) => assert_eq!(e.raw_os_error(), Some(32)),
        }
        let Done::Trimmed(1, trimming::TrimEnd::Saved(copy)) = rx.recv().unwrap() else {
            panic!("expected the queued trim");
        };
        let mut published = None;
        let _ = copy_to_clipboard(copy.keep(), |paths| {
            published = Some(std::fs::read(&paths[0]).unwrap());
            Ok(())
        });
        assert_eq!(std::fs::read(source).unwrap(), b"source");
        if moved.exists() {
            assert_eq!(std::fs::read(moved).unwrap(), b"the trim");
            assert_eq!(std::fs::read(placed).unwrap(), b"a later file");
        }
        assert!(published.is_none_or(|bytes| bytes == b"the trim"));
    }

    #[test]
    fn a_trim_cannot_delete_a_later_copy_when_the_window_is_gone() {
        let dir = TestDir::new("replaced-trim");
        let original = dir.join("clip.mp4");
        let temporary = dir.join("temp.mp4");
        std::fs::write(&temporary, b"copy").unwrap();
        let copy = PendingTrim::new(temporary)
            .unwrap()
            .place(&original)
            .unwrap();
        let placed = dir.join("clip (trimmed).mp4");
        assert_eq!(std::fs::read(&placed).unwrap(), b"copy");
        let moved = dir.join("taken.mp4");
        std::fs::rename(&placed, &moved).unwrap();
        std::fs::write(&placed, b"mine").unwrap();
        let (tx, rx) = mpsc::channel();
        drop(rx);
        report_trim(Ok(copy), &AtomicBool::new(false), 1, &tx);
        assert_eq!(std::fs::read(placed).unwrap(), b"mine");
        assert_eq!(std::fs::read(moved).unwrap(), b"copy");
    }

    /// Apply starts a trim; while a cancelled one winds down it waits for it with its place
    /// on the clipboard, and while one runs it does nothing. A clip shorter than a trim can keep has Apply disabled.
    #[test]
    fn apply_waits_for_a_cancelled_trim_and_holds_for_a_short_clip() {
        let (asked, mut queued) = (ClipTicket::at_sequence(7), None);
        assert!(apply_now(None, asked, &mut queued));
        assert!(!apply_now(Some(false), asked, &mut queued) && queued.is_none());
        assert!(!apply_now(Some(true), asked, &mut queued));
        assert_eq!(queued, Some(asked));
        let l = clip_layout(Size { w: 1000, h: 640 }, 100);
        let mut bar = clip_bar(
            l.bar,
            100,
            &ClipBarState {
                trimming: true,
                ..bar_state()
            },
        );
        let apply = |bar: &Bar| {
            bar.controls
                .iter()
                .find(|c| c.id == ControlId::TrimApply)
                .map(|c| c.state)
        };
        hold_apply(&mut bar, true);
        assert_eq!(apply(&bar), Some(ControlState::Disabled));
        hold_apply(&mut bar, false);
        assert_eq!(apply(&bar), Some(ControlState::Normal));
        assert!(too_short_to_trim(29, 60));
        assert!(!too_short_to_trim(30, 60));
    }

    /// The focus before the clip bar: the thumb with a clip loaded; in trim mode the two
    /// handles, none while a trim runs. Trim mode opened from the keyboard puts the focus
    /// on the start handle; from the mouse, nowhere.
    #[test]
    fn trim_mode_focus_goes_through_the_handles() {
        use ControlId::*;
        assert_eq!(focus_lead_for(false, false, true), [ClipTimeline]);
        assert!(focus_lead_for(false, false, false).is_empty());
        assert_eq!(focus_lead_for(true, false, true), [TrimStart, TrimEnd]);
        assert!(focus_lead_for(true, true, true).is_empty());
        let l = clip_layout(Size { w: 1000, h: 640 }, 100);
        let bar = clip_bar(
            l.bar,
            100,
            &ClipBarState {
                trimming: true,
                ..bar_state()
            },
        );
        let lead = focus_lead_for(true, false, true);
        let mut at = None;
        let walk: Vec<ControlId> = (0..6)
            .filter_map(|_| {
                at = next_clip_focus(&bar, lead, at, false);
                at
            })
            .collect();
        assert_eq!(
            walk,
            [
                TrimStart, TrimEnd, ClipPlay, TrimCancel, TrimApply, TrimStart
            ]
        );
        assert_eq!(entry_focus(true), Some(TrimStart));
        assert_eq!(entry_focus(false), None);
    }

    /// A player's drop waits for its thread: it happens elsewhere, never on the window's.
    #[test]
    fn a_dropped_player_never_waits_on_the_window_thread() {
        /// Its drop waits (up to 2 s) for the test's word, then says it has run.
        struct Slow(Receiver<()>, Sender<()>);
        impl Drop for Slow {
            fn drop(&mut self) {
                let _ = self.0.recv_timeout(Duration::from_secs(2));
                let _ = self.1.send(());
            }
        }
        let (go, wait) = mpsc::channel();
        let (ran, done) = mpsc::channel();
        drop_elsewhere("test-drop", Slow(wait, ran));
        // Here at once: had the drop run on this thread, it would have given up waiting
        // and gone, and this word would find no one.
        assert!(go.send(()).is_ok());
        assert!(done.recv_timeout(Duration::from_secs(5)).is_ok());
    }

    #[test]
    fn scalar_blend_chases_progress_and_respects_reduced_motion() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut chase = ScalarBlend::new(0.0, FAST_EASE);
        assert_eq!(chase.at(t0, true), 0.0);
        assert!(!chase.running(t0, true));
        assert!(chase.set(0.4, t0, true));
        assert!(chase.running(at(50), true));
        // Decelerate at 83/167 ms is well past halfway toward 0.4.
        let mid = chase.at(at(83), true);
        assert!(mid > 0.3 && mid < 0.4, "{mid}");
        // Mid-flight target update continues seamlessly from `mid` without jumping back.
        assert!(chase.set(0.8, at(83), true));
        assert!((chase.at(at(83), true) - mid).abs() < 1e-5);
        assert!((chase.at(at(83 + 167), true) - 0.8).abs() < 1e-5);
        assert!(!chase.running(at(83 + 167), true));
        // Animations off: snaps immediately and never runs.
        assert!(chase.set(1.0, at(300), false));
        assert_eq!(chase.at(at(300), false), 1.0);
        assert!(!chase.running(at(300), false));
    }

    #[test]
    fn glyph_swap_cross_fades_over_83_ms_and_reverses_smoothly() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut g = GlyphSwap::new(PLAY_ICON);
        assert_eq!(g.fade_at(t0, true), None);
        g.set(PAUSE_ICON, t0, true);
        assert_eq!(g.fade_at(t0, true), Some((PLAY_ICON, 0.0)));
        let reached = g.fade_at(at(20), true).map(|(_, k)| k).unwrap_or(0.0);
        assert!(reached > 0.3 && reached < 1.0, "{reached}");
        // Reversing halfway starts from where it got to (no flash).
        g.set(PLAY_ICON, at(20), true);
        let back = g.fade_at(at(20), true);
        assert!(
            back.is_some_and(|(old, k)| old == PAUSE_ICON && (k - (1.0 - reached)).abs() < 0.02),
            "{reached} vs {back:?}"
        );
        assert_eq!(g.fade_at(at(20 + 83), true), None);
        // Animations off: settled at once.
        g.set(PAUSE_ICON, at(200), false);
        assert_eq!(g.fade_at(at(200), false), None);
    }

    #[test]
    fn settled_presence_starts_at_one_and_still_animates_out() {
        let t0 = Instant::now();
        let mut p = settled_presence(TIP, true, t0);
        assert!(p.shown());
        assert!(!p.running(t0));
        assert_eq!(p.at(t0), None);
        // Turning it off still animates out over TIP (167 ms linear).
        p.set(false, t0);
        assert!(p.running(t0));
        let mid = p.at(t0 + Duration::from_millis(83)).map(|a| a.opacity);
        assert!(mid.is_some_and(|o| o > 0.4 && o < 0.6), "{mid:?}");
        assert!(!p.running(t0 + Duration::from_millis(167)));
    }

    #[test]
    fn open_trace_does_not_spin_before_due() {
        let t0 = Instant::now();
        let mut trace = OpenTrace::default();
        assert_eq!(trace.due(), None);

        trace.start(t0);
        let due = trace.due().expect("open trace due time");
        assert_eq!(due, t0 + OPEN_TRACE);
        // Before `due`, the settled window does not need a frame (zero 240 Hz idle spin).
        let mid = t0 + Duration::from_millis(200);
        assert!(!trace.due().is_some_and(|t| mid >= t));
        assert_eq!(trace.frame(mid), None);

        // At `due`, a single timer wakeup fires and clears `due()`.
        assert!(trace.due().is_some_and(|t| due >= t));
        let summary = trace.frame(due);
        assert!(summary.is_some());
        assert_eq!(trace.due(), None);
    }

    #[test]
    fn a_moved_clip_never_replaces_the_clipboard_with_a_dead_path() -> std::io::Result<()> {
        let dir = TestDir::new("copy-path");
        let clip = dir.join("clip.mp4");
        let moved = dir.join("moved.mp4");
        std::fs::write(&clip, b"recording")?;
        let mut published = Vec::new();
        let mut copy = || {
            copy_to_clipboard(clip.clone(), |paths| {
                published.extend_from_slice(paths);
                Ok(())
            })
        };
        let present = copy();
        std::fs::rename(&clip, &moved)?;
        let absent = copy();
        std::fs::create_dir(&clip)?;
        let folder = copy();
        assert_eq!(published, [clip]);
        assert!(matches!(present, Done::Copied(Ok(()))));
        for result in [absent, folder] {
            assert!(matches!(result, Done::Missing));
        }
        Ok(())
    }

    /// Something copied since the clip's copy was asked for stays on the clipboard: the clip
    /// is not on it, and nothing failed, so the window says neither. The window stays hidden.
    #[test]
    fn a_newer_copy_is_no_failed_copy() {
        let window = hidden_window(Path::new("no-such-clip.mp4"));
        let said = |copy| {
            let mut s = window.state.borrow_mut();
            s.toast = None;
            assert!(s.tx.send(Done::Copied(copy)).is_ok());
            s.turn(Instant::now());
            s.toast.take().map(|t| t.text)
        };
        assert_eq!(said(Err(ClipError::Newer)), None);
        assert_eq!(said(Err(ClipError::Busy)).as_deref(), Some(COPY_FAILED));
        assert_eq!(said(Ok(())).as_deref(), Some(COPIED));
    }

    /// Trim left and entered again before the first strip's worker has stopped: its answer
    /// asks for the frames once more, and a decode that fails by itself is not repeated.
    /// The window stays hidden; the workers find no clip.
    #[test]
    fn a_strip_stopped_and_wanted_again_is_asked_for_once_more() {
        let clip = PathBuf::from("no-such-clip.mp4");
        let window = hidden_window(&clip);
        let mut s = window.state.borrow_mut();
        let generation = s.renderer.generation();
        let trim = Some(TrimEdit {
            range: TrimRange { first: 0, last: 99 },
            drag: None,
        });
        s.frames = 100;
        s.trim = trim;
        s.request_strip();
        s.leave_trim(Instant::now());
        s.trim = trim;
        s.request_strip();
        s.strip_loaded(Err("cancelled"), generation, &clip);
        assert!(s.strip_job.is_some(), "asked for again");
        s.strip_loaded(Err("disk"), generation, &clip);
        assert!(s.strip_job.is_none(), "a failed decode is not repeated");
        // One worker each for the first request and the one after its answer.
        let answered = |s: &State| s.rx.recv_timeout(Duration::from_secs(30)).is_ok();
        assert!(answered(&s) && answered(&s));
        // Left for good: nothing more is asked for.
        s.request_strip();
        s.leave_trim(Instant::now());
        s.strip_loaded(Err("cancelled"), generation, &clip);
        assert!(s.strip_job.is_none());
        assert!(answered(&s));
        assert!(s.rx.try_recv().is_err());
    }

    /// A closed clip's memory is given back once, after its player and a strip still being
    /// decoded for it are both gone, and not at all when it was not asked for.
    #[test]
    fn a_closed_clip_gives_its_memory_back_once_after_its_last_decoder() {
        use std::sync::atomic::AtomicUsize;
        static GIVEN: AtomicUsize = AtomicUsize::new(0);
        fn give_back() {
            GIVEN.fetch_add(1, Ordering::SeqCst);
        }
        let given = || GIVEN.swap(0, Ordering::SeqCst);
        let closing = |strip: Option<&Arc<StripJob>>, asked: bool| Closing {
            player: None,
            strip: strip.map(Arc::clone),
            give_back: asked.then(|| Arc::new(give_back) as Wake),
        };

        // The player goes first: the stopped strip still holds its decoder.
        let worker = Arc::new(StripJob::default());
        drop(closing(Some(&worker), true));
        assert_eq!(given(), 0);
        drop(worker);
        assert_eq!(given(), 1);

        // The strip goes first, or none was being decoded.
        let worker = Arc::new(StripJob::default());
        let last = closing(Some(&worker), true);
        drop(worker);
        assert_eq!(given(), 0);
        drop(last);
        assert_eq!(given(), 1);
        drop(closing(None, true));
        assert_eq!(given(), 1);

        // The last window in an idle helper.
        let worker = Arc::new(StripJob::default());
        drop(closing(Some(&worker), false));
        drop(worker);
        drop(closing(None, false));
        assert_eq!(given(), 0);
    }

    /// A toast that comes in over a clip is painted whole before its frames stop: it stays
    /// so for as long as it holds. The window stays hidden.
    #[test]
    fn a_toast_over_a_clip_comes_to_rest_whole() {
        let window = hidden_window(Path::new("no-such-clip.mp4"));
        snip_render::assert_last_frame_is_settled(
            "the clip window's toast",
            Duration::from_secs(1),
            &(255, 0),
            || {
                let mut s = window.state.borrow_mut();
                // As if on screen, at rest.
                (s.shown, s.animate, s.whole) = (true, true, false);
                s.toast = None;
                s.show_toast(ToastKind::Note, "Saved");
                s.parts.clear();
                let since = s.toast.as_ref().map(|t| t.since);
                ((255, i32::MAX), since.unwrap_or_else(Instant::now))
            },
            |drawn, now| {
                let mut s = window.state.borrow_mut();
                if !s.needs_frame(now) {
                    return None;
                }
                s.toast_frame(now);
                if !s.parts.is_empty()
                    && let Some(t) = s.toast_shown(now)
                {
                    *drawn = (t.opacity, t.offset);
                }
                s.parts.clear();
                Some(*drawn)
            },
        );
    }
}
