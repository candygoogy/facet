//! The record bar ("Recording toolbar") while a recording runs: the record controls' bar
//! ([`record_bar`]) in a transient window of the kit, so Windows gives it its material, its
//! rounded corners, its border and its shadow, as the capture bar has them. At the Start it
//! takes the overlay's Start bar's place, looking as it did, and turns into the record bar
//! in one change of windows ([`ControlBar::take_over`]). Otherwise it enters and
//! leaves with the bars' popup motion (a fade over 83 ms and an 8 DIP slide from
//! the zone's side over 367 ms; out over 167 ms), moving the window, never repainting for
//! it. Its front slot is fitted to what it shows; when that needs another width (from the
//! Start bar's, at a pause or resume, at 10:00, 1:00:00 and 10:00:00), a window that shows
//! is never resized: a second window, laid out at the new width with the same right edge,
//! shows under it and the first fades out on top ([`crate::bar_swap`]),
//! so Stop never moves. It is never in the video, and never takes the focus on its own: a
//! click on a button leaves it in the window being recorded. A click on the bar's surface
//! (the time, the panel) asks for it: the bar takes the foreground, Tab, Shift+Tab and the
//! arrows move the focus ring round its buttons, Enter and Space press, and Esc gives the
//! focus back to the window that had it, as the bar's leave does. The focus, the hover,
//! a press and Narrator's description follow the bar to its new window when it changes.
//!
//! The bar is painted whole whenever it changes (a hover, a press, a switch, a pause, a
//! window move) and whenever its time slot (`time_slot_repaint_ms`) or microphone level
//! mark ([`MicMeter`]) ticks, avoiding partial-present (`Present1` dirty-rect) blanking on
//! flip-sequential composition swap chains. The recording dot is a DirectComposition layer
//! over the swap chain ([`record_dot`]), pulsed by the compositor: a still recording paints
//! once a second, for the clock. Its tooltips show in a [`Layer`] of their own
//! after Windows' hover time; the greyed microphone's (its reason) comes from this module's
//! own hit test, since `Bar::hover` skips it.

use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

use snip_geometry::video::even_size;
use snip_geometry::{Point, Rect};
use snip_ipc::MicState;
use snip_media::audio::{AudioSourceState, Silent};
use snip_render::window::transient::{self, Frame, Host, Placement};
use snip_render::{
    Appear, BAR, Backdrop, Bar, BarAnimations, ControlId, ControlState, Handover, MicMeter,
    Presence, RecMic, RecordBarState, RecordBarView, Renderer, StartBarState, Surface, TIP,
    TOOLBAR_SLIDE_DIP, Tooltip, decelerate, paint_record_bar, paint_tooltip_with,
    paused_word_share, record_bar_with_slot, record_dot, record_slot_px, slot_fit_key, start_bar,
    start_slot_px, time_slot_repaint_ms, tooltip_for,
};
use snip_win::{WinError, announce};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::UI::Accessibility::{
    ROLE_SYSTEM_CHECKBUTTON, ROLE_SYSTEM_PUSHBUTTON, ROLE_SYSTEM_TOOLBAR,
};
use windows::Win32::UI::Controls::{
    STATE_SYSTEM_FOCUSABLE, STATE_SYSTEM_UNAVAILABLE, WM_MOUSELEAVE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_CONTROL, VK_DOWN,
    VK_ESCAPE, VK_LEFT, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, EVENT_OBJECT_FOCUS, EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_STATECHANGE,
    GetCursorPos, GetForegroundWindow, GetWindowRect, IsIconic, IsWindow, IsWindowVisible,
    STATE_SYSTEM_CHECKED, STATE_SYSTEM_FOCUSED, SetForegroundWindow, WA_INACTIVE, WM_ACTIVATE,
    WM_CLOSE, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
};
use windows::core::{Interface, PCWSTR, w};

use crate::bar_swap::{Step, Swap};
use crate::layer::{Layer, MAX_FRAME_DEFERS, fade_due};

/// The bar window's class.
const CLASS: PCWSTR = w!("FacetRecordBar");
/// Its title: `snip_render::RECORD_BAR_NAME` (a test checks they match).
const NAME: PCWSTR = w!("Recording toolbar");
/// A recording's length whose time takes the widest front slot ("10:00:00"): the bar's
/// windows' buffers are made that wide, so no change of width resizes them.
const WIDEST_MS: u64 = 36_000_000;
/// Room around a tooltip for its shadow, in DIPs.
const TIP_REACH_DIP: f32 = 16.0;
/// Duration of the brief in-place opacity cross-fade (`0.0 -> 1.0`) when a pre-warmed
/// counting record bar takes over from the overlay's morphed toolbar pill.
const MORPH_HANDOVER_MS: f32 = 36.0;

/// Pending morph-aligned reveal: pre-warms the hidden window at `alpha = 0.0` (click-through)
/// and paints once onto the visible flip-model swap chain so DWM already holds the rendered
/// counting bar before revealing, then cross-fades `0.0 -> 1.0` in place with zero slide (or
/// flips straight to `1.0` when `fade` is false / animations are off).
#[derive(Debug, Clone, Copy)]
enum MorphReveal {
    /// Waiting until `at`; `primed` becomes `true` once the window has shown at `alpha = 0.0`
    /// and completed its visible-swap-chain paint.
    Waiting {
        at: Instant,
        primed: bool,
        fade: bool,
    },
    /// Cross-fading `alpha: 0.0 -> 1.0` in place since `since`.
    Fading { since: Instant },
}
/// The greyed microphone's reasons (`RecMic::Unavailable`).
pub const MIC_BLOCKED: &str = "We don\u{2019}t have access to your microphone.";
/// The reason when there is no microphone.
pub const MIC_MISSING: &str = "No microphone found";

/// What a click on the bar asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarAction {
    /// Pause or resume.
    PauseResume,
    /// Stop and keep the clip.
    Stop,
    /// Stop and throw it away.
    Discard,
    /// Turn the system sound over.
    SystemSound,
    /// Turn the microphone over.
    Microphone,
}

/// The action of the bar's button `id`.
pub fn action_of(id: ControlId) -> Option<BarAction> {
    Some(match id {
        ControlId::RecPause => BarAction::PauseResume,
        ControlId::RecStop => BarAction::Stop,
        ControlId::RecDiscard => BarAction::Discard,
        ControlId::RecSystemSound => BarAction::SystemSound,
        ControlId::RecMicrophone => BarAction::Microphone,
        _ => return None,
    })
}

/// The microphone as Core hears of it, from the recorder's state.
pub fn mic_state(s: AudioSourceState) -> MicState {
    match s {
        AudioSourceState::Active | AudioSourceState::Silent(Silent::DeviceChanged) => MicState::On,
        AudioSourceState::Silent(Silent::Off) => MicState::Off,
        AudioSourceState::Silent(Silent::NoDevice) => MicState::Missing,
        AudioSourceState::Silent(Silent::Blocked) => MicState::Blocked,
    }
}

/// The microphone switch for `m`: greyed with its reason when it cannot record.
pub fn rec_mic(m: MicState) -> RecMic {
    match m {
        MicState::On => RecMic::On,
        MicState::Off => RecMic::Off,
        MicState::Missing => RecMic::Unavailable(MIC_MISSING),
        MicState::Blocked => RecMic::Unavailable(MIC_BLOCKED),
    }
}

/// The microphone switch as the bar shows it. A click shows the asked state at once (off
/// for certain, on in hope); the recorder's reports are ignored until one shows it has
/// acted on the click (on, or blocked or missing, for a switch turned on; off for one
/// turned off), so a report made before the click never flips the switch back. From then
/// on the reports are shown as they come: blocked or missing only when the recorder says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MicSwitch {
    wanted: bool,
    shown: MicState,
    /// A click the recorder has not acted on yet.
    pending: bool,
}

impl MicSwitch {
    /// The switch at the start: as the job asks, the recorder's reports shown from the first.
    pub fn new(wanted: bool) -> MicSwitch {
        MicSwitch {
            wanted,
            shown: if wanted { MicState::On } else { MicState::Off },
            pending: false,
        }
    }

    /// Whether the microphone is asked for.
    pub fn wanted(&self) -> bool {
        self.wanted
    }

    /// What the bar and Core show.
    pub fn shown(&self) -> MicState {
        self.shown
    }

    /// The user (or Core) turned it on or off: shown at once.
    pub fn ask(&mut self, on: bool) {
        if on == self.wanted {
            return;
        }
        self.wanted = on;
        self.shown = if on { MicState::On } else { MicState::Off };
        self.pending = true;
    }

    /// The recorder reports `reported`; what to show now.
    pub fn heard(&mut self, reported: MicState) -> MicState {
        let acted = if self.wanted {
            reported != MicState::Off
        } else {
            reported == MicState::Off
        };
        if self.pending && !acted {
            return self.shown;
        }
        self.pending = false;
        self.shown = reported;
        self.shown
    }
}

/// The control under `p` for its tooltip, greyed ones included, the time slot excluded.
pub fn tip_target(bar: &Bar, p: Point) -> Option<ControlId> {
    bar.controls
        .iter()
        .find(|c| c.id != ControlId::RecTime && c.rect.contains(p))
        .map(|c| c.id)
}

/// A key on the bar while it has the keyboard focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarKey {
    /// Tab, Right or Down: the next button.
    Next,
    /// Shift+Tab, Left or Up: the one before.
    Previous,
    /// Enter or Space: press the focused button.
    Press,
    /// Esc: the focus goes back to the window that had it.
    Leave,
}

/// What a key on the focused bar does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyOutcome {
    /// The focus moves to this button.
    Focus(ControlId),
    /// The focused button is pressed.
    Act(BarAction),
    /// The bar gives the focus back.
    GiveBack,
}

/// The bar's key for a `WM_KEYDOWN` of `vk` with Shift or Ctrl held; `repeat` is Windows'
/// auto-repeat, which never presses a button again. Ctrl with any key is not the bar's.
pub fn key_of(vk: u16, shift: bool, ctrl: bool, repeat: bool) -> Option<BarKey> {
    if ctrl {
        return None;
    }
    Some(match vk {
        v if v == VK_TAB.0 && shift => BarKey::Previous,
        v if v == VK_TAB.0 || v == VK_RIGHT.0 || v == VK_DOWN.0 => BarKey::Next,
        v if v == VK_LEFT.0 || v == VK_UP.0 => BarKey::Previous,
        v if (v == VK_RETURN.0 || v == VK_SPACE.0) && !repeat => BarKey::Press,
        v if v == VK_ESCAPE.0 => BarKey::Leave,
        _ => return None,
    })
}

/// What `key` does on `bar` with `focus` on one of its buttons: the focus wraps round the
/// enabled buttons ([`Bar::next_focus`]: the time and a greyed switch are skipped); a press
/// acts only on an enabled button.
pub fn on_key(bar: &Bar, focus: Option<ControlId>, key: BarKey) -> Option<KeyOutcome> {
    match key {
        BarKey::Next | BarKey::Previous => Some(KeyOutcome::Focus(
            bar.next_focus(focus, key == BarKey::Previous),
        )),
        BarKey::Press => {
            let id = focus?;
            bar.controls
                .iter()
                .any(|c| c.id == id && c.state != ControlState::Disabled)
                .then(|| action_of(id))
                .flatten()
                .map(KeyOutcome::Act)
        }
        BarKey::Leave => Some(KeyOutcome::GiveBack),
    }
}

/// Whether a press at `p` asks for the keyboard focus: on the bar's own surface (the time
/// or the panel between the buttons), never on a button, greyed or not, so a click on a
/// button leaves the focus in the window being recorded.
pub fn takes_focus(bar: &Bar, p: Point) -> bool {
    bar.rect.contains(p) && tip_target(bar, p).is_none()
}

/// Snipping Tool's Narrator names of the sound switches, on and off.
const SOUND_ON: &str = "System audio unmuted. Select to mute system audio.";
const SOUND_OFF: &str = "System audio muted. Select to unmute system audio.";
const MIC_ON: &str = "Microphone unmuted. Select to mute microphone.";
const MIC_OFF: &str = "Microphone muted. Select to unmute microphone.";

/// What Narrator is told about the bar's window (its client object): a name, an MSAA role
/// and state flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Described {
    /// The name read out.
    pub name: &'static str,
    /// `ROLE_SYSTEM_*`.
    pub role: u32,
    /// `STATE_SYSTEM_*` flags.
    pub state: u32,
}

/// What Narrator is told with the keyboard `focus` on one of the bar's buttons, in `state`:
/// Snipping Tool's names, which follow the state (Pause or Resume, muted or
/// not; a greyed microphone's reason). With no focus, the toolbar itself.
pub fn described(state: &RecordBarState, focus: Option<ControlId>) -> Described {
    let focused = STATE_SYSTEM_FOCUSED | STATE_SYSTEM_FOCUSABLE.0;
    let button = |name| Described {
        name,
        role: ROLE_SYSTEM_PUSHBUTTON,
        state: focused,
    };
    let switch = |name, on: bool| Described {
        name,
        role: ROLE_SYSTEM_CHECKBUTTON,
        state: focused | if on { STATE_SYSTEM_CHECKED } else { 0 },
    };
    match focus {
        Some(ControlId::RecPause) if state.paused => button("Resume recording"),
        Some(ControlId::RecPause) => button("Pause recording"),
        Some(ControlId::RecStop) => button("Stop recording"),
        Some(ControlId::RecDiscard) => button("Discard recording"),
        Some(ControlId::RecSystemSound) if state.system_sound => switch(SOUND_ON, true),
        Some(ControlId::RecSystemSound) => switch(SOUND_OFF, false),
        Some(ControlId::RecMicrophone) => match state.mic {
            RecMic::On => switch(MIC_ON, true),
            RecMic::Off => switch(MIC_OFF, false),
            RecMic::Unavailable(reason) => Described {
                name: reason,
                role: ROLE_SYSTEM_CHECKBUTTON,
                state: focused | STATE_SYSTEM_UNAVAILABLE.0,
            },
        },
        _ => Described {
            name: snip_render::RECORD_BAR_NAME,
            role: ROLE_SYSTEM_TOOLBAR,
            state: 0,
        },
    }
}

impl Described {
    /// As the annotation helper takes it.
    fn description(&self) -> announce::Description<'static> {
        announce::Description {
            name: self.name,
            role: self.role,
            state: self.state,
        }
    }
}

/// What Narrator says when the bar's state turns from `was` to `now` (a pause, a resume, a
/// sound switch), in Snipping Tool's words (`PauseRecordingConfirmationOfAction`,
/// `ResumeRecordingConfirmationOfAction`, and the switches' names, which carry their
/// state). Several changes at once are said in that order; the time and a microphone that
/// turns grey (or comes back) say nothing.
pub fn state_speech(was: &RecordBarState, now: &RecordBarState) -> Vec<&'static str> {
    let mut said = Vec::new();
    if was.paused != now.paused {
        said.push(if now.paused {
            "Recording paused"
        } else {
            "Recording resumed"
        });
    }
    if was.system_sound != now.system_sound {
        said.push(if now.system_sound {
            SOUND_ON
        } else {
            SOUND_OFF
        });
    }
    match (was.mic, now.mic) {
        (RecMic::Off, RecMic::On) => said.push(MIC_ON),
        (RecMic::On, RecMic::Off) => said.push(MIC_OFF),
        _ => {}
    }
    said
}

/// The pointer and the keys on the bar's window, client coordinates (the bar's own).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Input {
    Move(Point),
    Leave,
    Down(Point),
    Up(Point),
    /// A key went down: its virtual key, Shift and Ctrl, and whether it repeats.
    Key {
        vk: u16,
        shift: bool,
        ctrl: bool,
        repeat: bool,
    },
    /// The window gained (`true`) or lost the activation.
    Active(bool),
}

thread_local! {
    /// What the bar's windows' procedure heard, for the loop, with the window that heard
    /// it (its handle's value).
    static INPUT: RefCell<Vec<(isize, Input)>> = const { RefCell::new(Vec::new()) };
    /// The bar HWND currently registered for `WM_MOUSELEAVE` via `TrackMouseEvent` (0 = none),
    /// avoiding a kernel syscall on every `WM_MOUSEMOVE` (1,000-4,000 Hz on gaming mice).
    static TRACKING_LEAVE: Cell<isize> = const { Cell::new(0) };
}

fn point(lp: LPARAM) -> Point {
    Point {
        x: i32::from((lp.0 & 0xffff) as u16 as i16),
        y: i32::from(((lp.0 >> 16) & 0xffff) as u16 as i16),
    }
}

/// The bar's window procedure: the kit's handling, then the pointer, queued for the loop;
/// a theme change is noted for it ([`crate::layer::note_theme_change`]).
unsafe extern "system" fn bar_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if let Some(r) = transient::frame_message(hwnd, msg) {
        return r;
    }
    snip_win::invalidate_monitors_if_changed(msg, wp.0);
    crate::layer::note_theme_change(msg, wp.0, lp.0);
    let input = match msg {
        WM_MOUSEMOVE => {
            let raw = hwnd.0 as isize;
            if TRACKING_LEAVE.with(Cell::get) != raw {
                let mut track = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                // SAFETY: `track` is a live, complete TRACKMOUSEEVENT for our own window.
                if unsafe { TrackMouseEvent(&mut track) }.is_ok() {
                    TRACKING_LEAVE.with(|c| c.set(raw));
                }
            }
            Some(Input::Move(point(lp)))
        }
        WM_MOUSELEAVE => {
            if TRACKING_LEAVE.with(Cell::get) == hwnd.0 as isize {
                TRACKING_LEAVE.with(|c| c.set(0));
            }
            Some(Input::Leave)
        }
        WM_LBUTTONDOWN => Some(Input::Down(point(lp))),
        WM_LBUTTONUP => Some(Input::Up(point(lp))),
        WM_KEYDOWN => {
            // SAFETY: plain calls.
            let (shift, ctrl) = unsafe {
                (
                    GetKeyState(i32::from(VK_SHIFT.0)) < 0,
                    GetKeyState(i32::from(VK_CONTROL.0)) < 0,
                )
            };
            Some(Input::Key {
                vk: (wp.0 & 0xffff) as u16,
                shift,
                ctrl,
                // Bit 30: the key was already down (Windows' auto-repeat).
                repeat: lp.0 & (1 << 30) != 0,
            })
        }
        WM_ACTIVATE => {
            let active = (wp.0 & 0xffff) as u32 != WA_INACTIVE;
            INPUT.with(|q| {
                q.borrow_mut()
                    .push((hwnd.0 as isize, Input::Active(active)))
            });
            // The default handling gives the window the keyboard focus.
            None
        }
        // Alt+F4 while it has the focus: the bar stays until the recording ends.
        WM_CLOSE => return LRESULT(0),
        _ => None,
    };
    if let Some(i) = input {
        INPUT.with(|q| q.borrow_mut().push((hwnd.0 as isize, i)));
        return LRESULT(0);
    }
    // SAFETY: the default handling of our own window's message.
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// One of the record bar's windows ([`crate::bar_swap`]).
struct Win {
    host: Host,
    /// The surface its content paints.
    surface: Surface,
    /// Its rectangle at rest, on the screen.
    rect: Rect,
}

/// The record bar's windows and its tooltip.
pub struct ControlBar {
    /// The first window, and from the first change of width the second.
    wins: Vec<Win>,
    /// Which window is the front, and the change of windows under way.
    swap: Swap,
    /// The rectangle a window is made at: its buffers hold every width of the bar.
    wide: Rect,
    /// The zone and the area the bar stays in (the monitor's work area).
    zone: Rect,
    area: Rect,
    scale_percent: u32,
    state: RecordBarState,
    /// The bar in window coordinates, and the window's top-left at rest.
    bar: Bar,
    origin: Point,
    /// The bar comes from above (it sits under the zone) or from below.
    from_above: bool,
    presence: Presence,
    placed: Placement,
    anims: BarAnimations,
    dark: bool,
    accent: [u8; 4],
    animate: bool,
    /// Since the recording began, or since the last pause or resume (`changed`).
    since: Instant,
    changed: bool,
    /// "Paused"'s share of the time slot when the last resume came, which fades out with it.
    word_from: f32,
    pressed: Option<ControlId>,
    /// Whether the pressed button was switched on (a sound switch): it shows pressed, then
    /// switched on again if the press is let go off it.
    pressed_checked: bool,
    pointer: Option<Point>,
    /// The control the pointer rests on, and since when.
    rest: Option<(ControlId, Instant)>,
    tip: Option<(Tooltip, Layer)>,
    tip_presence: Presence,
    tip_backdrop: Backdrop,
    /// One more paint once the tooltip layer is shown (a flip-model swap chain may show
    /// nothing presented while its window was hidden).
    tip_stale: bool,
    hover_time: Duration,
    /// Out while the recorded window is minimised: it leaves and enters again as a bar
    /// ([`BAR`]), gone for input at once.
    away: bool,
    here: Presence,
    stale: bool,
    /// A button blended at the last frame: it is painted once more, where its blend ends.
    blended: bool,
    /// When the time slot next looks different: during a cross-fade, the moment it was
    /// painted, so the next frame of the compositor's clock paints it again.
    slot_due: Instant,
    /// The microphone's level line, when it next needs a frame (`None`: gone), and where
    /// its mark was last painted ([`meter_step`]).
    meter: MicMeter,
    meter_due: Option<Instant>,
    meter_drawn: i32,
    shown: bool,
    /// A paint failed (a graphics reset): the owner makes a new bar.
    broken: bool,
    /// The device the window's swap chain was made on.
    device: usize,
    /// The button with the keyboard focus: only after the user asked for it with a click
    /// on the bar's surface ([`takes_focus`]), until Esc, a click elsewhere or the bar's
    /// leave.
    focus: Option<ControlId>,
    /// The window that had the foreground before, which gets it back.
    previous: Option<HWND>,
    /// What Narrator was last told, for which focus: only changes are told.
    told: Option<(Option<ControlId>, Described)>,
    /// Shows a window, at the top or under another ([`show_bar`]; a test replaces it so
    /// nothing shows).
    show_window: fn(HWND, Option<HWND>),
    /// The recording counts down: Pause is greyed and the dot does not pulse yet.
    counting: bool,
    /// The Start bar this bar took the place of ([`ControlBar::take_over`]), placed as this
    /// one in the window's coordinates, and what it shows: the first window looks like it
    /// until the bar changes windows for the time's width; `None` from then.
    handover: Option<(Bar, StartBarState)>,
    /// The front slot's width the bar is laid out at, in pixels; the width fitted to the
    /// time, and the time's [`slot_fit_key`] it was fitted for.
    slot_px: i32,
    fit_px: i32,
    slot_key: usize,
    /// The front window has been painted whole since it showed: a change of windows can
    /// begin.
    settled: bool,
    /// Pending morph-aligned reveal: pre-warmed at `alpha = 0.0` while the overlay finishes
    /// morphing its standing mark-up toolbar, then cross-faded in place.
    morph_reveal: Option<MorphReveal>,
    /// Consecutive vblanks deferred while waiting for the visible swap chain's waitable.
    deferred: u8,
    /// The recording dot shows in a layer of its own over the window's swap chain, which
    /// the compositor pulses by itself ([`record_dot`]); false once a window could not, and
    /// the dot is painted with the bar again, its pulse at [`snip_render::PULSE_FRAME_MS`].
    dot_layer: bool,
}

/// Shows `hwnd`, at the top of the topmost windows, or directly under `under`.
fn show_bar(hwnd: HWND, under: Option<HWND>) {
    match under {
        Some(above) => transient::show_under(hwnd, above),
        None => transient::show(hwnd),
    }
}

/// Everything the bar's look depends on that is not its own state.
#[derive(Debug, Clone, Copy)]
pub struct Look {
    /// Windows' dark mode.
    pub dark: bool,
    /// The accent.
    pub accent: [u8; 4],
    /// "Animation effects".
    pub animate: bool,
}

impl ControlBar {
    /// The bar for `zone`, kept inside `area` (the monitor's work area) at `scale_percent`,
    /// hidden until [`ControlBar::show`].
    pub fn new(
        renderer: &Renderer,
        zone: Rect,
        area: Rect,
        scale_percent: u32,
        state: RecordBarState,
        look: Look,
    ) -> Result<ControlBar, WinError> {
        let slot_px = record_slot_px(state.elapsed_ms, state.paused, scale_percent);
        let placed_bar = record_bar_with_slot(zone, area, scale_percent, &state, slot_px);
        let rect = placed_bar.rect;
        // Made as wide as the Start bar or the widest time, whichever is wider, so its
        // buffers hold every width the bar takes.
        let start = start_slot_px(even_size(zone.size()), scale_percent);
        let widest = record_slot_px(WIDEST_MS, true, scale_percent);
        let px = start.max(slot_px).max(widest);
        let wide = record_bar_with_slot(zone, area, scale_percent, &state, px).rect;
        let mut host = Host::new(renderer, CLASS, NAME, Some(bar_proc), wide, false)?;
        let surface = host.place(rect, 0.0, NAME, look.dark)?;
        let now = Instant::now();
        let mut anims = BarAnimations::new(look.animate);
        let bar = placed_bar.translate(-rect.left, -rect.top);
        anims.bar_at_once(&bar);
        Ok(ControlBar {
            wins: vec![Win {
                host,
                surface,
                rect,
            }],
            swap: Swap::new(),
            wide,
            zone,
            area,
            scale_percent,
            state,
            from_above: from_above(rect, zone),
            bar,
            origin: Point {
                x: rect.left,
                y: rect.top,
            },
            presence: Presence::new(BAR, look.animate),
            placed: Placement {
                alpha: 0,
                y: rect.top,
            },
            anims,
            dark: look.dark,
            accent: look.accent,
            animate: look.animate,
            since: now,
            changed: false,
            word_from: 0.0,
            pressed: None,
            pressed_checked: false,
            pointer: None,
            rest: None,
            tip: None,
            tip_presence: Presence::new(TIP, look.animate),
            tip_backdrop: Backdrop::new(0.0),
            tip_stale: false,
            hover_time: snip_win::mouse_hover_time(),
            away: false,
            here: Presence::shown_at_once(BAR, look.animate),
            stale: true,
            blended: false,
            slot_due: now,
            meter: MicMeter::default(),
            meter_due: None,
            meter_drawn: 0,
            shown: false,
            broken: false,
            device: renderer.device().as_raw() as usize,
            focus: None,
            previous: None,
            told: None,
            show_window: show_bar,
            counting: false,
            handover: None,
            slot_px,
            fit_px: slot_px,
            slot_key: slot_fit_key(state.elapsed_ms, state.paused),
            settled: false,
            morph_reveal: None,
            deferred: 0,
            dot_layer: true,
        })
    }

    /// It shows at once where the overlay's Start bar was, looking as it did (`start`), in
    /// the same place and at its width: its window shows the Start bar, still. As soon as
    /// that is on screen, the bar changes windows ([`ControlBar::frame`]): the record bar at
    /// the time's width, the right edge and Stop where Start was, shows under it and the
    /// Start bar fades out on top, so the Start bar turns into the record bar in one change,
    /// nothing moving after it. The recording counts down meanwhile
    /// ([`ControlBar::set_counting`]); [`ControlBar::show`] at time 0 starts the clock.
    pub fn take_over(&mut self, start: StartBarState, now: Instant) {
        self.presence = Presence::shown_at_once(BAR, self.animate);
        self.since = now;
        self.changed = false;
        self.handover = Some((self.start_bar(&start), start));
        self.slot_px = start_slot_px(start.size, self.scale_percent);
        self.counting = true;
        self.layout(now);
    }

    /// Enters directly as the counting-down record bar (combined capture mode, where the
    /// overlay showed no Start bar): fades in and slides out from the selection's side on
    /// [`BAR`], with Pause disabled until the count ends ([`ControlBar::show`] at time 0
    /// starts the clock).
    pub fn enter_counting(&mut self, now: Instant) {
        self.cancel_morph_reveal(false);
        self.since = now;
        self.changed = false;
        self.counting = true;
        self.presence.set(true, now);
        self.layout(now);
        self.stale = true;
    }

    /// Pre-warms the window invisibly (`alpha = 0.0`, click-through) and paints its visible
    /// flip-model swap chain ahead of time while the overlay morphs its standing toolbar
    /// (mark-up toolbar or Start bar) into this bar's exact rectangle, then cross-fades
    /// smoothly into place at `now + delay` with zero blank first-show frame.
    ///
    /// With `delay == 0` or animations off, still performs a 0-delay 1-frame invisible prime
    /// before revealing at `alpha = 1.0` so DWM never flashes a blank acrylic rectangle.
    pub fn enter_counting_after(&mut self, delay: Duration, now: Instant) {
        self.enter_primed(true, delay, self.animate && !delay.is_zero(), now);
    }

    /// Shows the live (non-counting) record bar after a 0-delay 1-frame invisible prime
    /// (`alpha = 0.0` + click-through -> visible swap-chain paint -> in-place reveal), used
    /// when countdown is off or animations are off so no blank acrylic frame ever flashes.
    pub fn show_primed(&mut self, now: Instant) {
        self.enter_primed(false, Duration::ZERO, self.animate, now);
    }

    fn enter_primed(&mut self, counting: bool, delay: Duration, fade: bool, now: Instant) {
        if self.away {
            self.cancel_morph_reveal(true);
            self.since = now;
            self.changed = false;
            self.counting = counting;
            self.presence = Presence::shown_at_once(BAR, self.animate);
            self.layout(now);
            self.stale = true;
            return;
        }
        self.since = now;
        self.changed = false;
        self.counting = counting;
        let wait = if self.animate { delay } else { Duration::ZERO };
        self.morph_reveal = Some(MorphReveal::Waiting {
            at: now + wait,
            primed: false,
            fade: self.animate && fade,
        });
        self.layout(now);
        self.stale = true;
    }

    /// Clears any pending morph reveal, restoring click-through and optionally hiding a
    /// pre-warmed window that has not become visible yet.
    fn cancel_morph_reveal(&mut self, hide_if_unrevealed: bool) {
        if let Some(state) = self.morph_reveal.take()
            && matches!(state, MorphReveal::Waiting { .. })
        {
            transient::set_click_through(self.hwnd(), false);
            if hide_if_unrevealed && self.shown && !self.presence.shown() {
                self.front().host.hide();
                self.shown = false;
                self.placed.alpha = 0;
            }
        }
    }

    /// The Start bar `start` where this bar is, in the window's coordinates.
    fn start_bar(&self, start: &StartBarState) -> Bar {
        let placed = start_bar(self.zone, self.area, self.scale_percent, start);
        placed.translate(-self.origin.x, -self.origin.y)
    }

    /// Whether the recording counts down (Pause greyed, the dot still) from `now`.
    pub fn set_counting(&mut self, counting: bool, now: Instant) {
        if counting != self.counting {
            self.counting = counting;
            self.layout(now);
        }
    }

    /// Windows' "Animation effects" turned `on` or off during the recording: turned off,
    /// the bar, its buttons and its tooltip are where they go at once and nothing asks for
    /// frames; turned on, nothing replays.
    pub fn set_animate(&mut self, on: bool) {
        if on == self.animate {
            return;
        }
        self.animate = on;
        self.anims.set_enabled(on);
        self.presence.set_enabled(on);
        self.tip_presence.set_enabled(on);
        self.here.set_enabled(on);
        // What was painted moving is painted where it goes, at the next frame.
        self.stale = true;
    }

    /// Windows' theme or accent changed: the bar and its material take `dark` and `accent`
    /// on the next frame, its tooltip at once.
    pub fn set_theme(&mut self, dark: bool, accent: [u8; 4]) {
        if dark == self.dark && accent == self.accent {
            return;
        }
        self.dark = dark;
        self.accent = accent;
        self.end_swap();
        // Where the window is now, at its place in the motion; its size unchanged. The
        // spare takes the theme when it is next placed.
        let (alpha, y) = (f32::from(self.placed.alpha) / 255.0, self.placed.y);
        let w = self.front_mut();
        let rect = at_top(w.rect, y);
        match w.host.place(rect, alpha, NAME, dark) {
            Ok(s) => w.surface = s,
            Err(e) => tracing::warn!("record bar: cannot change the theme: {e}"),
        }
        self.tip_backdrop = Backdrop::new(0.0);
        // A tooltip showing stays, painted again in the new theme.
        if let Some((tip, layer)) = self.tip.as_mut() {
            let (scale, backdrop) = (self.scale_percent, &self.tip_backdrop);
            if let Err(e) = layer.paint(|p| paint_tooltip_with(p, tip, dark, scale, 1.0, backdrop))
            {
                tracing::warn!("record bar: tooltip: {e}");
            } else if layer.shown() {
                self.tip_stale = false;
            }
        }
        self.stale = true;
    }

    /// Whether it still works with `renderer` (no graphics reset since).
    pub fn usable_with(&self, renderer: &Renderer) -> bool {
        !self.broken && self.device == renderer.device().as_raw() as usize
    }

    /// It enters from `now` (unless it is in already: [`ControlBar::take_over`], or a
    /// morph-aligned reveal is already in flight); the recording's clock for the dot starts
    /// now, the countdown being over.
    pub fn show(&mut self, now: Instant) {
        self.since = now;
        self.changed = false;
        self.set_counting(false, now);
        if self.morph_reveal.is_none() {
            self.presence.set(true, now);
        }
        self.stale = true;
    }

    /// It leaves from `now`, returning keyboard focus to the window that had it before.
    pub fn leave(&mut self, now: Instant) {
        self.leave_with_focus(now, true);
    }

    /// It leaves from `now`, clearing its own keyboard focus without calling
    /// `SetForegroundWindow` on the previous window (used when another Facet window, such as
    /// the clip window, just took the foreground).
    pub fn leave_keeping_foreground(&mut self, now: Instant) {
        self.leave_with_focus(now, false);
    }

    fn leave_with_focus(&mut self, now: Instant, give_focus_back: bool) {
        self.cancel_morph_reveal(true);
        self.presence.set(false, now);
        self.tip_presence.set(false, now);
        self.pressed = None;
        if give_focus_back {
            self.give_back();
        } else {
            let _ = self.clear_focus();
        }
    }

    /// Whether its window shows (its first visible frame is on screen).
    pub fn on_screen(&self) -> bool {
        self.shown && !matches!(self.morph_reveal, Some(MorphReveal::Waiting { .. }))
    }

    /// Whether it has entered (or is on its way in) since it was made.
    pub fn entered(&self) -> bool {
        self.presence.shown() || self.morph_reveal.is_some()
    }

    /// Whether it has left.
    pub fn gone(&self, now: Instant) -> bool {
        !self.presence.shown() && !self.presence.running(now) && self.morph_reveal.is_none()
    }

    /// Out (`true`) from `now` while the recorded window is minimised, else back: it
    /// leaves and enters as a bar does, its tooltip fading out.
    pub fn set_away(&mut self, away: bool, now: Instant) {
        if away != self.away {
            self.away = away;
            let was_waiting =
                away && matches!(self.morph_reveal, Some(MorphReveal::Waiting { .. }));
            if away {
                self.cancel_morph_reveal(true);
            }
            self.stale = true;
            if was_waiting {
                // Pre-warming invisibly for a morph reveal: snap `here` out without playing a
                // fade from invisible, and mark logical `presence` shown so restoring the
                // recorded window brings the counting bar into view.
                self.here = Presence::new(BAR, self.animate);
                self.presence = Presence::shown_at_once(BAR, self.animate);
            } else {
                let gone = self.gone(now);
                turn_here(&mut self.here, away, gone, self.animate, now);
            }
            if away {
                self.release_press();
                self.rest = None;
                self.tip_presence.set(false, now);
                self.give_back();
            }
        }
    }

    /// What the bar shows now; a pause or resume (`paused` changed) cross-fades from `now`.
    pub fn set_state(&mut self, state: RecordBarState, now: Instant) {
        let said = state_speech(&self.state, &state);
        if state.paused != self.state.paused {
            self.word_from = if self.state.paused {
                let since_ms = now.saturating_duration_since(self.since).as_millis() as u64;
                paused_word_share(since_ms, self.animate && !self.counting)
            } else {
                0.0
            };
            self.since = now;
            self.changed = true;
        }
        let relayout = state.system_sound != self.state.system_sound
            || state.mic != self.state.mic
            || state.paused != self.state.paused;
        self.state = state;
        if relayout {
            self.layout(now);
        }
        if !said.is_empty() {
            self.say(&said.join(" "));
        }
        self.narrate();
    }

    /// Has Narrator say `text` about a change of state, focus or not (a click leaves the
    /// focus in the window being recorded), only while a client listens. The focused
    /// button's role and state follow first; its name then is `text`, as Snipping Tool's
    /// Pause button keeps one name and announces the state, until the focus moves (a focus
    /// event describes the next button whole). Unfocused, the toolbar's name is `text`
    /// until the bar next takes the focus.
    fn say(&mut self, text: &str) {
        if !self.shown || !announce::clients_listening() {
            return;
        }
        let hwnd = self.hwnd();
        let now = (self.focus, described(&self.state, self.focus));
        if self.focus.is_some() {
            announce::describe(hwnd, &now.1.description(), None);
        }
        if announce::announce(hwnd, text, announce::Urgency::Assertive) {
            // What the client object stands for is told: no name change event after it.
            self.told = Some(now);
        }
    }

    /// The zone moved (the recorded window did) at `now`, or the screen under it changed.
    pub fn follow(&mut self, zone: Rect, area: Rect, scale_percent: u32, now: Instant) {
        if (zone, area, scale_percent) != (self.zone, self.area, self.scale_percent) {
            let rescaled = scale_percent != self.scale_percent;
            self.zone = zone;
            self.area = area;
            self.scale_percent = scale_percent;
            if rescaled {
                // Widths at another scale: the slot is fitted again and takes its new width
                // at once (a window that shows changes for it on the next frame).
                self.fit_slot(true);
                self.slot_px = self.fit_px;
            }
            self.layout(now);
        }
    }

    /// The front window's handle.
    fn hwnd(&self) -> HWND {
        self.front().host.hwnd()
    }

    fn front(&self) -> &Win {
        &self.wins[self.swap.front()]
    }

    fn front_mut(&mut self) -> &mut Win {
        &mut self.wins[self.swap.front()]
    }

    /// Fits the front slot to the time again when what it shows needs another width (the
    /// time gained a digit, a pause or a resume), or at once with `force` (another scale).
    fn fit_slot(&mut self, force: bool) {
        let key = slot_fit_key(self.state.elapsed_ms, self.state.paused);
        if force || key != self.slot_key {
            self.slot_key = key;
            self.fit_px =
                record_slot_px(self.state.elapsed_ms, self.state.paused, self.scale_percent);
        }
    }

    /// The front slot's width the bar should have: the time's. (While the first window
    /// shows the Start bar, it keeps the Start bar's until the change of windows.)
    fn wanted_px(&self) -> i32 {
        self.fit_px
    }

    /// The bar's rectangle at rest on the screen, as laid out.
    fn screen_rect(&self) -> Rect {
        self.bar.rect.translate(self.origin.x, self.origin.y)
    }

    /// Whether the front window is not the bar it should be: another slot width, or a
    /// layout whose rectangle the window does not have yet.
    fn reshape_wanted(&self) -> bool {
        self.wanted_px() != self.slot_px || self.screen_rect() != self.front().rect
    }

    /// Lays the bar out again at `now` for its state and zone, and the tooltip fades out
    /// where it was until the pointer rests again. A hidden window takes the new rectangle
    /// at once; one that shows only ever moves, keeping its size: for another size the bar
    /// changes windows on its next frame ([`ControlBar::frame`]).
    fn layout(&mut self, now: Instant) {
        self.fit_slot(false);
        if !self.shown && self.handover.is_none() {
            self.slot_px = self.wanted_px();
        }
        let rect = self.relay(self.slot_px);
        let was = self.front().rect;
        let same_size = rect.width() == was.width() && rect.height() == was.height();
        if !self.shown && !same_size {
            let (alpha, dark) = (f32::from(self.placed.alpha) / 255.0, self.dark);
            let w = self.front_mut();
            match w.host.place(rect, alpha, NAME, dark) {
                Ok(s) => w.surface = s,
                Err(e) => tracing::warn!("record bar: cannot resize: {e}"),
            }
            w.rect = rect;
            self.placed.y = rect.top;
        } else if same_size && rect != was {
            self.end_swap();
            transient::move_to(self.hwnd(), rect.left, rect.top);
            self.front_mut().rect = rect;
            self.placed.y = rect.top;
        }
        self.rest = None;
        self.tip_presence.set(false, now);
        self.stale = true;
    }

    /// Begins a change of windows for the bar's new size: the spare (made now, the first
    /// time) is laid out at the new rectangle, the right edge where it was, and shown
    /// transparent directly under the front window; it becomes the front, painted whole by
    /// this frame. Nothing that shows changes size.
    fn begin_swap(&mut self, renderer: &Renderer) -> Result<(), WinError> {
        if self.wins.len() < 2 {
            let t0 = Instant::now();
            let host = Host::new(renderer, CLASS, NAME, Some(bar_proc), self.wide, false)?;
            tracing::info!(
                ms = t0.elapsed().as_secs_f32() * 1000.0,
                "record bar: second window made"
            );
            let surface = self.front().surface;
            self.wins.push(Win {
                host,
                surface,
                rect: self.wide,
            });
        }
        // The new window is the record bar: the Start bar stays, still, in the old one.
        self.handover = None;
        let px = self.wanted_px();
        let rect = self.relay(px);
        let dark = self.dark;
        let spare = &mut self.wins[self.swap.other()];
        spare.surface = spare.host.place(rect, 0.0, NAME, dark)?;
        spare.rect = rect;
        // Keep the spare click-through while it shows at alpha 0.0 under the front window;
        // `Step::Reveal` clears `WS_EX_TRANSPARENT` once the new window actually becomes
        // visible.
        transient::set_click_through(spare.host.hwnd(), true);
        if let Some(Step::Prepare { new, under }) = self.swap.begin() {
            let (hwnd, above) = (self.wins[new].host.hwnd(), self.wins[under].host.hwnd());
            (self.show_window)(hwnd, Some(above));
        }
        self.stale = true;
        Ok(())
    }

    /// Ends a change of windows under way at once: the new window shows, the old one hides.
    fn end_swap(&mut self) {
        let steps = self.swap.finish();
        self.apply_steps(steps);
    }

    /// Does the steps of a change of windows.
    fn apply_steps(&mut self, steps: Vec<Step>) {
        for step in steps {
            let hwnd_of = |i: usize| self.wins.get(i).map(|w| w.host.hwnd());
            match step {
                // Done by `begin_swap`, which lays the window out first.
                Step::Prepare { .. } => {}
                Step::Reveal(i) => {
                    if let Some(h) = hwnd_of(i) {
                        transient::set_click_through(h, false);
                        transient::set_opacity(h, f32::from(self.placed.alpha) / 255.0);
                    }
                }
                Step::Hand { old } => self.hand_over(old),
                Step::Fade { old, opacity } => {
                    if let Some(h) = hwnd_of(old) {
                        transient::set_opacity(h, opacity);
                    }
                }
                Step::Hide { old } => {
                    if let Some(w) = self.wins.get(old) {
                        w.host.hide();
                    }
                }
            }
        }
    }

    /// The old window `old` of a change lets the pointer through to the new one under it.
    /// The keyboard focus, if the bar has it, moves to the new window; Narrator's
    /// description of the bar goes there first, so the focus event Windows raises reads
    /// the same button.
    fn hand_over(&mut self, old: usize) {
        let Some(old) = self.wins.get(old).map(|w| w.host.hwnd()) else {
            return;
        };
        transient::set_click_through(old, true);
        let front = self.hwnd();
        transient::set_click_through(front, false);
        if let Some((_, d)) = self.told {
            announce::describe(front, &d.description(), None);
        }
        if self.focus.is_none() {
            return;
        }
        // SAFETY: plain calls; both windows are ours, on this thread. The bar's process has
        // the foreground, so it may give it to its other window.
        let moved = unsafe {
            if GetForegroundWindow() == old {
                let _ = SetForegroundWindow(front);
                let _ = SetFocus(Some(front));
            }
            GetForegroundWindow() == front
        };
        if !moved {
            tracing::info!("record bar: the focus did not move to the new window");
            self.focus = None;
            self.stale = true;
        }
    }

    /// Whether the pointer is over the front window now.
    fn pointer_over_front(&self) -> bool {
        let (mut p, mut r) = (POINT::default(), RECT::default());
        // SAFETY: live locals; our own window.
        let known =
            unsafe { GetCursorPos(&mut p).is_ok() && GetWindowRect(self.hwnd(), &mut r).is_ok() };
        known && p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
    }

    /// Whether one of the bar's windows has the foreground.
    fn ours_in_front(&self) -> bool {
        // SAFETY: plain call.
        let foreground = unsafe { GetForegroundWindow() };
        self.wins.iter().any(|w| w.host.hwnd() == foreground)
    }

    /// Lays the bar out with its front slot `px` wide: its buttons keep their hover, press
    /// and focus, the pointer its place on the screen. The bar's rectangle on the screen at
    /// rest.
    fn relay(&mut self, px: i32) -> Rect {
        let placed =
            record_bar_with_slot(self.zone, self.area, self.scale_percent, &self.state, px);
        self.slot_px = px;
        let rect = placed.rect;
        // The pointer has not moved on the screen: in the window it moves as much the other
        // way.
        if let Some(p) = &mut self.pointer {
            p.x -= rect.left - self.origin.x;
            p.y -= rect.top - self.origin.y;
        }
        let mut bar = placed.translate(-rect.left, -rect.top);
        if self.counting
            && let Some(c) = bar
                .controls
                .iter_mut()
                .find(|c| c.id == ControlId::RecPause)
        {
            c.state = ControlState::Disabled;
        }
        bar.hover(self.pointer);
        if let Some(id) = self.pressed
            && let Some(c) = bar.controls.iter_mut().find(|c| c.id == id)
            && c.state != ControlState::Disabled
        {
            self.pressed_checked = c.state == ControlState::Checked;
            c.state = ControlState::Pressed;
        }
        // A focused switch that turned grey hands the focus on.
        if let Some(id) = self.focus
            && bar
                .controls
                .iter()
                .any(|c| c.id == id && c.state == ControlState::Disabled)
        {
            self.focus = Some(bar.next_focus(Some(id), false));
        }
        self.bar = bar;
        self.from_above = from_above(rect, self.zone);
        self.origin = Point {
            x: rect.left,
            y: rect.top,
        };
        if let Some((_, start)) = self.handover {
            let fresh = self.start_bar(&start);
            if let Some((bar, _)) = &mut self.handover {
                *bar = fresh;
            }
        }
        rect
    }

    /// Handles what the pointer did on the bar since the last turn; the buttons clicked.
    pub fn take_input(&mut self, now: Instant) -> Vec<BarAction> {
        let inputs = INPUT.with(|q| std::mem::take(&mut *q.borrow_mut()));
        let mut actions = Vec::new();
        if !self.presence.shown() || self.away {
            return actions;
        }
        for (from, i) in inputs {
            let Some(w) = self
                .wins
                .iter()
                .position(|w| w.host.hwnd().0 as isize == from)
            else {
                continue;
            };
            // During a change of windows the two differ in their left edge: a point in the
            // window that heard it, in the bar's coordinates (the front window's at rest).
            let front = w == self.swap.front();
            let (dx, dy) = (
                self.wins[w].rect.left - self.origin.x,
                self.wins[w].rect.top - self.origin.y,
            );
            let at = |p: Point| Point {
                x: p.x + dx,
                y: p.y + dy,
            };
            match i {
                Input::Move(p) => {
                    let p = at(p);
                    self.pointer = Some(p);
                    if self.bar.hover(Some(p)) {
                        self.stale = true;
                    }
                    self.rest_on(tip_target(&self.bar, p), now);
                }
                Input::Leave => {
                    // The old window of a change hears the pointer leave for the new one
                    // under it, which hears it move: not a leave of the bar.
                    if !front && self.pointer_over_front() {
                        continue;
                    }
                    self.pointer = None;
                    if self.bar.hover(None) {
                        self.stale = true;
                    }
                    self.release_press();
                    self.rest_on(None, now);
                }
                Input::Down(p) => {
                    let p = at(p);
                    self.release_press();
                    if self.focus.is_none() && takes_focus(&self.bar, p) {
                        self.take_focus();
                    }
                    if let Some(id) = self.bar.hit(p)
                        && let Some(c) = self.bar.controls.iter_mut().find(|c| c.id == id)
                    {
                        // A switched-on switch shows its press too, blending as any button.
                        self.pressed_checked = c.state == ControlState::Checked;
                        c.state = ControlState::Pressed;
                        self.pressed = Some(id);
                        self.stale = true;
                    }
                    // A press hides the tooltip until the pointer rests again.
                    self.rest = None;
                    self.tip_presence.set(false, now);
                }
                Input::Up(p) => {
                    let p = at(p);
                    let pressed = self.pressed;
                    self.release_press();
                    if let Some(id) = pressed
                        && self.bar.hit(p) == Some(id)
                        && let Some(a) = action_of(id)
                    {
                        actions.push(a);
                    }
                }
                Input::Key {
                    vk,
                    shift,
                    ctrl,
                    repeat,
                } => {
                    if self.focus.is_none() {
                        continue;
                    }
                    let Some(key) = key_of(vk, shift, ctrl, repeat) else {
                        continue;
                    };
                    // A key hides the tooltip, as a press does.
                    self.rest = None;
                    self.tip_presence.set(false, now);
                    match on_key(&self.bar, self.focus, key) {
                        Some(KeyOutcome::Focus(id)) => {
                            self.focus = Some(id);
                            self.stale = true;
                        }
                        Some(KeyOutcome::Act(a)) => actions.push(a),
                        Some(KeyOutcome::GiveBack) => self.give_back(),
                        None => {}
                    }
                }
                Input::Active(false) => {
                    // The focus moved from the old window of a change to the new one.
                    if !front && self.ours_in_front() {
                        continue;
                    }
                    // A click elsewhere, Alt+Tab: the focus is gone, and so is its ring.
                    if self.focus.take().is_some() {
                        self.stale = true;
                    }
                    self.previous = None;
                }
                Input::Active(true) => {}
            }
        }
        self.narrate();
        actions
    }

    /// Tells Narrator what has the focus now, when it changed: the button that took it
    /// (a focus event), its new name (Pause became Resume) or its new state (a switch
    /// turned). Nothing before the bar first takes the keyboard focus; without it later,
    /// the toolbar is described again, quietly.
    fn narrate(&mut self) {
        let now = (self.focus, described(&self.state, self.focus));
        if self.told == Some(now) || (self.told.is_none() && self.focus.is_none()) {
            return;
        }
        let event = match (self.told, now) {
            (_, (None, _)) => None,
            (Some((was, _)), (is, _)) if was != is => Some(EVENT_OBJECT_FOCUS),
            (None, _) => Some(EVENT_OBJECT_FOCUS),
            (Some((_, old)), (_, new)) if old.name != new.name => Some(EVENT_OBJECT_NAMECHANGE),
            _ => Some(EVENT_OBJECT_STATECHANGE),
        };
        self.told = Some(now);
        announce::describe(self.hwnd(), &now.1.description(), event);
    }

    /// The user asked for the keyboard focus (a click on the bar's surface): the bar takes
    /// the foreground, which a click on it allows (its process had the last input), and its
    /// first button the focus ring. The window that had the foreground is kept to give it
    /// back. Nothing changes if Windows refuses.
    fn take_focus(&mut self) {
        let hwnd = self.hwnd();
        // SAFETY: plain calls; `hwnd` is our own window, on this thread.
        let (before, now_in_front) = unsafe {
            let before = GetForegroundWindow();
            let _ = SetForegroundWindow(hwnd);
            let _ = SetFocus(Some(hwnd));
            (before, GetForegroundWindow() == hwnd)
        };
        if !now_in_front {
            tracing::info!("record bar: the foreground was refused");
            return;
        }
        if before != hwnd && !before.is_invalid() {
            self.previous = Some(before);
        }
        self.focus = Some(self.bar.next_focus(None, false));
        self.stale = true;
    }

    /// Clears the bar's keyboard focus and returns the window that had the foreground
    /// before, if any.
    fn clear_focus(&mut self) -> Option<HWND> {
        let previous = self.previous.take();
        self.focus.take()?;
        self.stale = true;
        self.narrate();
        previous
    }

    /// Gives the keyboard focus back to the window that had it before, if the bar still has
    /// the foreground: on Esc, at its leave, or when it goes away with a minimised window
    /// (which is not brought back: Windows then picks the next window itself).
    fn give_back(&mut self) {
        let Some(w) = self.clear_focus() else {
            return;
        };
        if !self.ours_in_front() {
            return;
        }
        // SAFETY: plain calls; `w` may have closed since, which IsWindow tells.
        unsafe {
            if IsWindow(Some(w)).as_bool() && !IsIconic(w).as_bool() {
                let _ = SetForegroundWindow(w);
            }
        }
    }

    /// Lets go of the pressed button.
    fn release_press(&mut self) {
        if let Some(id) = self.pressed.take() {
            if let Some(c) = self.bar.controls.iter_mut().find(|c| c.id == id)
                && c.state == ControlState::Pressed
            {
                c.state = if self.pressed_checked {
                    ControlState::Checked
                } else {
                    ControlState::Normal
                };
            }
            self.bar.hover(self.pointer);
            self.stale = true;
        }
    }

    /// The pointer rests on `id` (or nothing) from `now`: a new tooltip after the hover time.
    fn rest_on(&mut self, id: Option<ControlId>, now: Instant) {
        if self.rest.map(|(r, _)| r) == id {
            return;
        }
        self.rest = id.map(|id| (id, now));
        self.tip_presence.set(false, now);
    }

    /// Whether it needs a frame at `now` (moving, fading, a hover blend, something to
    /// repaint; one more to land it or its tooltip once in, or hide it once gone:
    /// [`fade_due`]); otherwise
    /// [`ControlBar::next_due`] says when it wakes.
    pub fn needs_frame(&self, now: Instant) -> bool {
        if let Some(MorphReveal::Waiting { at, primed, .. }) = self.morph_reveal {
            return !primed || self.stale || now >= at;
        }
        if matches!(self.morph_reveal, Some(MorphReveal::Fading { .. })) {
            return true;
        }
        // Made during the countdown, it waits hidden for its entrance without frames.
        let on = self.presence.shown() || self.presence.running(now);
        let whole = self.placed.alpha == u8::MAX && self.placed.y == self.origin.y;
        fade_due(self.shown, whole, &[&self.presence, &self.here], now)
            || self.tip.as_ref().is_some_and(|(_, tip)| {
                fade_due(tip.shown(), tip.whole(), &[&self.tip_presence], now)
            })
            || self.tip_stale
            || on
                && !self.away
                && (self.stale
                    || self.blended
                    || self.anims.running(now)
                    || !self.swap.still()
                    || self.reshape_wanted()
                    || (self.presence.shown() && now >= self.slot_due)
                    || self.meter_due.is_some_and(|t| now >= t)
                    || self.tip_due(now))
    }

    /// When it next needs a frame while still: the pending morph reveal, the clock's next
    /// change, the microphone's level line, or the tooltip.
    pub fn next_due(&self) -> Option<Instant> {
        if let Some(MorphReveal::Waiting { at, .. }) = self.morph_reveal {
            return Some(at);
        }
        if self.away || !self.presence.shown() {
            return None;
        }
        let tip = self
            .rest
            .filter(|_| !self.tip_presence.shown())
            .map(|(_, t)| t + self.hover_time);
        let due = [tip, self.meter_due]
            .into_iter()
            .flatten()
            .fold(self.slot_due, Instant::min);
        Some(due)
    }

    /// Whether the microphone's level line shows: the microphone on, the recording running
    /// (not counting down, not paused), the bar in.
    fn meter_on(&self) -> bool {
        self.state.mic == RecMic::On
            && !self.state.paused
            && !self.counting
            && !self.away
            && self.presence.shown()
    }

    fn tip_due(&self, now: Instant) -> bool {
        self.rest
            .is_some_and(|(_, t)| !self.tip_presence.shown() && now >= t + self.hover_time)
    }

    /// One frame at `now` with `elapsed_ms` recorded and the microphone's latest peak
    /// `mic_peak` (0.0 to 1.0): moves and fades the window, paints what changed, changes
    /// windows for a new width ([`crate::bar_swap`]), shows or hides the tooltip.
    pub fn frame(
        &mut self,
        renderer: &Renderer,
        now: Instant,
        elapsed_ms: u64,
        mic_peak: f32,
    ) -> Result<(), WinError> {
        if let Some(MorphReveal::Waiting { at, primed, fade }) = self.morph_reveal {
            if !self.shown {
                // Frame 1: paint and show invisibly (`alpha = 0.0`, click-through) so the
                // window is already live in DWM before any visible pixel appears.
                self.state.elapsed_ms = elapsed_ms;
                self.anims.update(&self.bar, None, now);
                let _ = self.paint(now, 0)?;
                let hwnd = self.hwnd();
                transient::set_click_through(hwnd, true);
                transient::set_opacity(hwnd, 0.0);
                transient::move_to(hwnd, self.origin.x, self.origin.y);
                (self.show_window)(hwnd, None);
                self.shown = true;
                self.settled = false;
                self.placed = Placement {
                    alpha: 0,
                    y: self.origin.y,
                };
                self.stale = true;
                return Ok(());
            }
            if !primed {
                // Frame 2: paint onto the now-visible flip-model swap chain while still at
                // `alpha = 0.0`, eliminating any blank acrylic frame on reveal.
                self.state.elapsed_ms = elapsed_ms;
                self.stale = false;
                self.anims.update(&self.bar, None, now);
                if !self.paint(now, 0)? {
                    return Ok(());
                }
                self.settled = true;
                self.morph_reveal = Some(MorphReveal::Waiting {
                    at,
                    primed: true,
                    fade,
                });
                if now < at {
                    return Ok(());
                }
            } else if now < at {
                if self.stale {
                    // State/theme refresh while waiting at `alpha = 0.0`.
                    self.state.elapsed_ms = elapsed_ms;
                    self.stale = false;
                    self.anims.update(&self.bar, None, now);
                    if self.paint(now, 0)? {
                        self.settled = true;
                    }
                }
                return Ok(());
            }
            transient::set_click_through(self.hwnd(), false);
            self.presence = Presence::shown_at_once(BAR, self.animate);
            self.morph_reveal =
                (self.animate && fade).then_some(MorphReveal::Fading { since: now });
        }
        let handover_alpha = match self.morph_reveal {
            Some(MorphReveal::Fading { since }) => {
                let elapsed = now.saturating_duration_since(since).as_secs_f32() * 1000.0;
                if elapsed >= MORPH_HANDOVER_MS || !self.animate {
                    self.morph_reveal = None;
                    1.0
                } else {
                    decelerate(elapsed / MORPH_HANDOVER_MS).clamp(0.0, 1.0)
                }
            }
            _ => 1.0,
        };
        self.state.elapsed_ms = elapsed_ms;
        let on = self.meter_on();
        self.meter.update(on, mic_peak, now, self.animate);
        let appear = self.presence.at(now);
        let here = self.here.at(now);
        let at = |a: Option<Appear>, shown: bool| match a {
            Some(a) => Some((a.opacity, a.slide)),
            None => shown.then_some((1.0, 1.0)),
        };
        let (Some((opacity, slide)), Some((here_opacity, here_slide))) = (
            at(appear, self.presence.shown()),
            at(here, self.here.shown()),
        ) else {
            self.end_swap();
            // Gone or away before it turned: the Start bar is no longer on screen to turn
            // from, so it comes back as the record bar.
            self.handover = None;
            self.front().host.hide();
            self.shown = false;
            self.tip = None;
            self.tip_stale = false;
            return Ok(());
        };
        let (opacity, slide) = (opacity * here_opacity * handover_alpha, slide * here_slide);
        let at_rest = appear.is_none() && here.is_none() && self.morph_reveal.is_none();
        // The time may have gained a digit.
        self.fit_slot(false);
        if !at_rest {
            // The bar enters, leaves or goes away: one window moves and fades.
            self.end_swap();
        }
        if !self.shown && self.handover.is_none() && self.reshape_wanted() {
            // Not on screen yet: the window takes the new size at once.
            self.layout(now);
        }
        // A new size changes windows, once the bar is at rest and its window painted whole
        // since it showed, never during another change (the next waits for it).
        let begun =
            self.shown && at_rest && self.settled && self.swap.still() && self.reshape_wanted();
        if begun && let Err(e) = self.begin_swap(renderer) {
            self.broken = true;
            return Err(e);
        }
        let dir = if self.from_above { -1.0 } else { 1.0 };
        let f = Frame {
            opacity,
            offset: dir * (1.0 - slide) * TOOLBAR_SLIDE_DIP,
            done: at_rest,
        };
        let to = Placement::of(&f, self.origin.y, self.scale_percent);
        let since_ms = now.saturating_duration_since(self.since).as_millis() as u64;
        if self.stale || !self.shown {
            self.stale = false;
            self.anims.update(&self.bar, None, now);
            let _ = self.paint(now, since_ms)?;
        } else if self.anims.running(now) || self.blended || self.handover.is_some() {
            let _ = self.paint(now, since_ms)?;
        } else {
            let slot = now >= self.slot_due;
            let mic = self.meter_due.is_some_and(|t| now >= t)
                && meter_step(self.meter.reach(now, self.animate), self.scale_percent)
                    != self.meter_drawn;
            if slot || mic {
                let _ = self.paint(now, since_ms)?;
            }
        }
        self.blended = self.anims.running(now);
        self.meter_due = self
            .meter
            .repaint_ms(now, self.animate)
            .map(|ms| now + Duration::from_millis(ms));
        if self.shown {
            if !begun {
                // The next step of a change of windows, after this frame's present.
                let steps = self.swap.frame(now, self.animate);
                self.apply_steps(steps);
            }
            let revealed = self.placed.alpha == 0 && to.alpha > 0;
            transient::apply_placement(self.hwnd(), self.origin.x, self.placed, to);
            self.placed = to;
            if revealed {
                // First non-zero LWA_ALPHA frame: schedule one whole present now that
                // DWM is actively composing the layered window, so an alpha-0 prime can
                // never leave a blank acrylic bar behind.
                self.stale = true;
            }
        } else {
            // Show at alpha 0.0 first and ask for one more whole paint on the now-visible
            // flip-model swap chain before revealing: a flip-model swap chain may discard
            // frames presented while hidden, which otherwise flashed a bare acrylic frame.
            let hwnd = self.hwnd();
            transient::set_opacity(hwnd, 0.0);
            transient::move_to(hwnd, self.origin.x, to.y);
            (self.show_window)(hwnd, None);
            self.shown = true;
            self.settled = false;
            self.placed = Placement { alpha: 0, y: to.y };
            self.stale = true;
        }
        self.tip_frame(renderer, now)
    }

    /// Paints the entire bar and presents the full frame (`Present(1, 0)`).
    ///
    /// Partial-present (`Present1` dirty rects) is deliberately avoided on this small
    /// (`<= 30 Hz`) `WS_EX_LAYERED` composition swap chain so DWM/driver moves, stalls, or
    /// 2-buffer rotation can never leave the bar blank outside the time slot.
    ///
    /// Drains `target.frame_ready()` and defers up to [`MAX_FRAME_DEFERS`] vblanks when the
    /// visible swap chain is still busy, preventing blocking `Present(1, 0)` stalls on
    /// multi-window ticks. Returns `Ok(false)` when deferred (with `self.stale = true`).
    fn paint(&mut self, now: Instant, since_ms: u64) -> Result<bool, WinError> {
        let front = self.swap.front();
        let hwnd = self.wins[front].host.hwnd();
        let Some(target) = self.wins[front].host.target_mut() else {
            self.broken = true;
            return Ok(true);
        };
        let ready = target.frame_ready();
        // SAFETY: plain query on our own window handle.
        let visible = self.shown && unsafe { IsWindowVisible(hwnd) }.as_bool();
        if visible && !ready && self.deferred < MAX_FRAME_DEFERS {
            self.deferred += 1;
            self.stale = true;
            return Ok(false);
        }
        self.deferred = 0;

        let motion = self.anims.motion(now);
        // The first window looks like the Start bar until the change of windows.
        let handover = self
            .handover
            .as_ref()
            .map(|(start, _)| Handover { start, share: 0.0 });
        let mut view = RecordBarView {
            bar: &self.bar,
            state: &self.state,
            since_ms,
            changed: self.changed,
            word_from: self.word_from,
            dark: self.dark,
            accent: self.accent,
            surface: self.front().surface,
            focus: self.focus,
            motion: &motion,
            // Nothing pulses before the recording begins.
            animate: self.animate && !self.counting,
            handover,
            mic_level: self.meter.reach(now, self.animate),
            dot_layer: false,
        };
        let Some(target) = self.wins[front].host.target_mut() else {
            self.broken = true;
            return Ok(true);
        };
        if self.dot_layer {
            // The dot in its layer first: shown from this commit, at worst a compositor frame
            // before the present that leaves it out of the bar.
            let dot = record_dot(&view, self.since);
            match target.show_dot(dot.as_ref()) {
                Ok(true) => view.dot_layer = dot.is_some(),
                Ok(false) => self.dot_layer = false,
                Err(e) => {
                    tracing::warn!("record bar: the dot is painted with the bar: {e}");
                    let _ = target.show_dot(None);
                    self.dot_layer = false;
                }
            }
        }
        let wait = time_slot_repaint_ms(&view);
        let drawn = meter_step(view.mic_level, self.scale_percent);
        let painted = target.begin().and_then(|mut p| {
            p.clear([0, 0, 0, 0]);
            paint_record_bar(&mut p, &view);
            p.finish()
        });
        let presented = painted.and_then(|()| {
            if visible && ready {
                target.present_immediate()
            } else {
                target.present()
            }
        });
        if presented.is_err() {
            self.broken = true;
        } else if self.shown {
            self.settled = true;
        }
        self.slot_due = now + Duration::from_millis(wait);
        self.meter_drawn = drawn;
        presented.map(|()| true)
    }

    /// The tooltip: shown once the pointer has rested for the hover time, faded in and out.
    fn tip_frame(&mut self, renderer: &Renderer, now: Instant) -> Result<(), WinError> {
        if self.tip_due(now)
            && let Some((id, _)) = self.rest
        {
            let screen_bar = self.bar.translate(self.origin.x, self.origin.y);
            if let Some(t) = tooltip_for(&screen_bar, id, self.area) {
                let reach = snip_geometry::dip_to_px(TIP_REACH_DIP, self.scale_percent);
                let window = Rect {
                    left: t.rect.left - reach,
                    top: t.rect.top - reach,
                    right: t.rect.right + reach,
                    bottom: t.rect.bottom + reach,
                };
                let mut layer = match self.tip.take() {
                    Some((_, mut l)) if l.usable_with(renderer) => {
                        l.place(window)?;
                        l
                    }
                    _ => Layer::new(renderer, w!("Facet tooltip"), window)?,
                };
                let local = Tooltip {
                    text: t.text.clone(),
                    rect: t.rect.translate(-window.left, -window.top),
                    crumb: t.crumb,
                };
                let (dark, scale, backdrop) = (self.dark, self.scale_percent, &self.tip_backdrop);
                layer.paint(|p| paint_tooltip_with(p, &local, dark, scale, 1.0, backdrop))?;
                self.tip = Some((local, layer));
                self.tip_stale = false;
                self.tip_presence.set(true, now);
            } else {
                self.rest = None;
            }
        }
        let opacity = match self.tip_presence.at(now) {
            Some(a) => a.opacity,
            None if self.tip_presence.shown() => 1.0,
            None => 0.0,
        };
        if let Some((local, layer)) = self.tip.as_mut() {
            if opacity <= 0.0 {
                layer.hide();
                self.tip_stale = false;
            } else {
                if self.tip_stale && layer.shown() {
                    self.tip_stale = false;
                    let (dark, scale, backdrop) =
                        (self.dark, self.scale_percent, &self.tip_backdrop);
                    layer.paint(|p| paint_tooltip_with(p, local, dark, scale, 1.0, backdrop))?;
                }
                let first = !layer.shown();
                layer.set_opacity(opacity);
                layer.show();
                if first {
                    // Once more at the next frame now that it shows: a flip-model swap
                    // chain may show nothing presented while its window was hidden.
                    self.tip_stale = true;
                }
            }
        }
        Ok(())
    }
}

/// Where the microphone's mark is drawn at `reach` ([`RecordBarView::mic_level`]) at
/// `scale_percent`, in quarter pixels of its widening (12 DIPs all the way): a frame whose
/// mark lands on the same step needs no repaint.
fn meter_step(reach: f32, scale_percent: u32) -> i32 {
    (reach * 12.0 * 4.0 * scale_percent as f32 / 100.0).round() as i32
}

/// The bar's `here` turned out (`away`) or back at `now`: it fades, unless the bar is not
/// on its way in or shown (`gone`: made during the countdown while the recorded window
/// was minimised), when it is set at once, so its entrance never plays a fade-out.
fn turn_here(here: &mut Presence, away: bool, gone: bool, animate: bool, now: Instant) {
    if gone {
        *here = if away {
            Presence::new(BAR, animate)
        } else {
            Presence::shown_at_once(BAR, animate)
        };
    } else {
        here.set(!away, now);
    }
}

/// `r` with its top edge at `y`, its size kept.
fn at_top(r: Rect, y: i32) -> Rect {
    Rect {
        top: y,
        bottom: y + (r.bottom - r.top),
        ..r
    }
}

/// Whether a bar at `rect` comes from above: it sits under the zone's middle.
fn from_above(rect: Rect, zone: Rect) -> bool {
    i64::from(rect.top) + i64::from(rect.bottom) >= i64::from(zone.top) + i64::from(zone.bottom)
}

#[cfg(test)]
mod tests {
    use super::*;
    use snip_render::record_bar;

    const ZONE: Rect = Rect {
        left: 100,
        top: 100,
        right: 1380,
        bottom: 820,
    };
    const AREA: Rect = Rect {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1040,
    };
    const DARK: Look = Look {
        dark: true,
        accent: [215, 120, 0, 255],
        animate: true,
    };
    const LIGHT: Look = Look {
        dark: false,
        ..DARK
    };
    const REDUCED_MOTION: Look = Look {
        animate: false,
        ..DARK
    };

    fn software_renderer() -> Renderer {
        let Ok(renderer) = Renderer::new(snip_render::Backend::Software) else {
            panic!("no software renderer");
        };
        renderer
    }

    fn bar_state(elapsed_ms: u64, mic: RecMic) -> RecordBarState {
        RecordBarState {
            paused: false,
            elapsed_ms,
            system_sound: true,
            mic,
        }
    }

    fn initial_state() -> RecordBarState {
        bar_state(0, rec_mic(MicState::Off))
    }

    fn hidden_bar(
        renderer: &Renderer,
        zone: Rect,
        state: RecordBarState,
        look: Look,
    ) -> ControlBar {
        let Ok(mut bar) = ControlBar::new(renderer, zone, AREA, 100, state, look) else {
            panic!("no record bar");
        };
        bar.show_window = |_, _| {};
        bar
    }

    #[test]
    fn the_window_title_is_the_record_bars_name() {
        // SAFETY: a static, NUL-terminated wide string.
        let name = unsafe { NAME.to_string() }.unwrap_or_default();
        assert_eq!(name, snip_render::RECORD_BAR_NAME);
    }

    #[test]
    fn the_greyed_microphone_has_a_tooltip_target_and_the_time_none() {
        let state = bar_state(0, rec_mic(MicState::Blocked));
        let bar = record_bar(ZONE, AREA, 100, &state);
        let mic = bar
            .controls
            .iter()
            .find(|c| c.id == ControlId::RecMicrophone)
            .map(|c| c.rect)
            .unwrap_or(ZONE);
        let centre = Point {
            x: (mic.left + mic.right) / 2,
            y: (mic.top + mic.bottom) / 2,
        };
        // `Bar::hit` skips it, the tooltip's own test does not.
        assert_eq!(bar.hit(centre), None);
        assert_eq!(tip_target(&bar, centre), Some(ControlId::RecMicrophone));
        let tip = tooltip_for(&bar, ControlId::RecMicrophone, AREA).map(|t| t.text);
        assert_eq!(tip.as_deref(), Some(MIC_BLOCKED));
        let time = bar.controls[0].rect;
        let in_time = Point {
            x: time.left + 2,
            y: time.top + 2,
        };
        assert_eq!(tip_target(&bar, in_time), None);
        // Under the zone: it comes from above.
        assert!(from_above(bar.rect, ZONE));
    }

    #[test]
    fn a_microphone_click_shows_at_once_and_stale_reports_are_ignored() {
        let mut m = MicSwitch::new(false);
        assert_eq!(m.heard(MicState::Off), MicState::Off);
        // Turned on: shown on at once, and the recorder's old "off" does not flip it back.
        m.ask(true);
        assert_eq!(m.shown(), MicState::On);
        assert_eq!(m.heard(MicState::Off), MicState::On);
        // The recorder acted: blocked shows only now.
        assert_eq!(m.heard(MicState::Blocked), MicState::Blocked);
        // Turned off: off at once, a late "blocked" is ignored, then off is confirmed.
        m.ask(false);
        assert_eq!(m.shown(), MicState::Off);
        assert_eq!(m.heard(MicState::Blocked), MicState::Off);
        assert_eq!(m.heard(MicState::Off), MicState::Off);
        // Once acted on, reports are shown as they come (the device went away).
        let mut on = MicSwitch::new(true);
        assert_eq!(on.heard(MicState::On), MicState::On);
        assert_eq!(on.heard(MicState::Missing), MicState::Missing);
        assert!(on.wanted());
    }

    /// The frame that first shows the bar asks for one more whole paint at the next frame
    /// (2026-12-04: the bar showed dark at its entrance, its first present before the show
    /// not on screen); after that, a still bar paints only its time slot. Nothing shows: the
    /// window stays hidden.
    #[test]
    fn the_frame_that_shows_the_bar_asks_for_a_whole_paint_after_it() {
        let renderer = software_renderer();
        let mut bar = hidden_bar(&renderer, ZONE, initial_state(), REDUCED_MOTION);
        let t0 = Instant::now();
        bar.show(t0);
        assert!(bar.frame(&renderer, t0, 0, 0.0).is_ok());
        assert!(bar.shown);
        assert_eq!(bar.placed.alpha, 0);
        assert!(bar.stale, "one more whole paint once it shows");
        assert!(bar.needs_frame(t0));
        assert!(bar.frame(&renderer, t0, 0, 0.0).is_ok());
        assert_eq!(bar.placed.alpha, 255);
        assert!(
            bar.stale,
            "first non-zero LWA_ALPHA frame schedules one whole paint while DWM composes it"
        );
        assert!(bar.frame(&renderer, t0, 0, 0.0).is_ok());
        assert!(!bar.stale);
    }

    /// A pause's cross-fade in the time slot asks for the display's next frame after each
    /// paint (the loop paces it on the compositor's clock); once it has settled, the slot
    /// waits for its next change. Nothing shows.
    #[test]
    fn the_time_slot_cross_fades_on_every_display_frame() {
        let renderer = software_renderer();
        let state = bar_state(5_000, rec_mic(MicState::Off));
        let mut bar = hidden_bar(&renderer, ZONE, state, DARK);
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        bar.show(t0);
        // In and settled, then paused.
        for ms in [0, 1, 1_000] {
            assert!(bar.frame(&renderer, at(ms), 5_000, 0.0).is_ok());
        }
        let paused = RecordBarState {
            paused: true,
            ..state
        };
        bar.set_state(paused, at(1_000));
        for ms in [1_000, 1_010, 1_020] {
            assert!(bar.frame(&renderer, at(ms), 5_000, 0.0).is_ok());
            assert!(bar.needs_frame(at(ms)), "the fade's next frame at {ms} ms");
        }
        assert!(bar.frame(&renderer, at(1_300), 5_000, 0.0).is_ok());
        assert!(!bar.needs_frame(at(1_300)));
        assert_eq!(bar.next_due(), Some(at(2_000)), "\"Paused\" takes its turn");
    }

    /// Taking over from the Start bar at the Start: in its place at once, no entrance, Pause
    /// greyed while the recording counts down. Its window shows the Start bar, still, until
    /// it has been painted on screen; then one change of windows turns it into the record
    /// bar at the time's width, Stop where Start was; nothing moves after. Time 0 makes
    /// Pause usable. Nothing shows.
    #[test]
    fn it_takes_over_from_the_start_bar_in_place() {
        let renderer = software_renderer();
        let state = bar_state(0, RecMic::Off);
        let mut bar = hidden_bar(&renderer, ZONE, state, DARK);
        let start = StartBarState {
            size: snip_geometry::Size { w: 1280, h: 720 },
            system_sound: true,
            mic: RecMic::Off,
        };
        let t0 = Instant::now();
        bar.take_over(start, t0);
        assert!(bar.entered());
        let placed = start_bar(ZONE, AREA, 100, &start).rect;
        assert_eq!((bar.origin.x, bar.origin.y), (placed.left, placed.top));
        let pause = |b: &ControlBar| {
            b.bar
                .controls
                .iter()
                .find(|c| c.id == ControlId::RecPause)
                .map(|c| c.state)
        };
        assert_eq!(pause(&bar), Some(ControlState::Disabled));
        // Its first frame on screen, then the whole paint once it shows: the Start bar.
        for ms in [0, 4] {
            let at = t0 + Duration::from_millis(ms);
            assert!(bar.frame(&renderer, at, 0, 0.0).is_ok());
            assert!(
                bar.shown && bar.handover.is_some(),
                "the Start bar at {ms} ms"
            );
            assert!(bar.swap.still());
        }
        // Then straight into the change of windows for the time's narrower slot: the
        // spare, laid out as the record bar with the right edge and Stop where the Start
        // bar had them, shows under the first, which stays the Start bar, then lets the
        // pointer through, fades out on top and hides. No window changes size.
        let on_screen = |b: &ControlBar| b.bar.rect.translate(b.origin.x, b.origin.y);
        let cell = |b: &Bar, id| b.controls.iter().find(|c| c.id == id).map(|c| c.rect);
        let start_bar = start_bar(ZONE, AREA, 100, &start);
        let start_cell = cell(&start_bar, ControlId::RecStart);
        assert_eq!(on_screen(&bar), placed);
        assert_eq!((bar.wins.len(), bar.swap.front()), (1, 0));
        let fitted = record_bar(ZONE, AREA, 100, &state).rect;
        let t = t0 + Duration::from_millis(8);
        assert!(bar.needs_frame(t));
        let old = swap_through(&mut bar, &renderer, t, 0);
        assert_eq!((old, bar.swap.front()), (0, 1));
        assert!(bar.handover.is_none(), "the new window is the record bar");
        assert_eq!(on_screen(&bar), fitted);
        assert_eq!(bar.wins[1].rect, fitted);
        assert_eq!(bar.wins[0].rect, placed, "the first window kept its size");
        assert_eq!(fitted.right, placed.right);
        assert!(fitted.width() < placed.width());
        let stop =
            cell(&bar.bar, ControlId::RecStop).map(|r| r.translate(bar.origin.x, bar.origin.y));
        assert_eq!(stop, start_cell);
        let quiet = t + Duration::from_millis(400);
        assert!(bar.frame(&renderer, quiet, 0, 0.0).is_ok());
        assert!(!bar.needs_frame(quiet + Duration::from_millis(1)));
        bar.show(t0 + Duration::from_secs(3));
        assert_eq!(pause(&bar), Some(ControlState::Normal));
        // At 10:00 the time gains a digit: the other window takes the wider bar, the right
        // edge kept.
        let t1 = t0 + Duration::from_secs(4);
        assert_eq!(swap_through(&mut bar, &renderer, t1, 600_000), 1);
        let wider = on_screen(&bar);
        assert!(wider.width() > fitted.width(), "{wider:?}");
        assert_eq!(wider.right, placed.right);
        assert_eq!((bar.wins[0].rect, bar.wins[1].rect), (wider, fitted));
        // A pause makes it wider still, to fit "Paused"; the resume brings it back.
        let t2 = t1 + Duration::from_secs(1);
        let paused = RecordBarState {
            paused: true,
            elapsed_ms: 600_000,
            ..state
        };
        bar.set_state(paused, t2);
        assert_eq!(swap_through(&mut bar, &renderer, t2, 600_000), 0);
        let paused_at = on_screen(&bar);
        assert!(paused_at.width() > wider.width(), "{paused_at:?}");
        assert_eq!(paused_at.right, placed.right);
        let t3 = t2 + Duration::from_secs(1);
        bar.set_state(
            RecordBarState {
                paused: false,
                ..paused
            },
            t3,
        );
        assert_eq!(swap_through(&mut bar, &renderer, t3, 600_000), 1);
        assert_eq!(on_screen(&bar), wider);
    }

    /// Runs the frames of one change of windows from `t`, `elapsed_ms` into the recording,
    /// checking each step: prepared and painted under the old window, revealed, then the
    /// old window lets the pointer through and fades over 167 ms; at the end it hides and
    /// is the spare. The old window's index.
    fn swap_through(
        bar: &mut ControlBar,
        renderer: &Renderer,
        t: Instant,
        elapsed_ms: u64,
    ) -> usize {
        use windows::Win32::UI::WindowsAndMessaging::{
            GWL_EXSTYLE, GetWindowLongPtrW, WS_EX_TRANSPARENT,
        };
        let click_through = |h: HWND| {
            // SAFETY: plain call on our own window.
            unsafe { GetWindowLongPtrW(h, GWL_EXSTYLE) & WS_EX_TRANSPARENT.0 as isize != 0 }
        };
        let at = |ms: u64| t + Duration::from_millis(ms);
        let old = bar.swap.front();
        assert!(bar.swap.still());
        assert!(bar.frame(renderer, at(0), elapsed_ms, 0.0).is_ok());
        assert_eq!(bar.swap.front(), 1 - old, "prepared and painted");
        let (new_hwnd, old_hwnd) = (bar.wins[1 - old].host.hwnd(), bar.wins[old].host.hwnd());
        assert!(
            click_through(new_hwnd) && !click_through(old_hwnd),
            "the transparent spare stays click-through until Reveal"
        );
        assert_eq!(bar.wins[old].rect.right, bar.wins[1 - old].rect.right);
        assert!(bar.needs_frame(at(4)));
        assert!(bar.frame(renderer, at(4), elapsed_ms, 0.0).is_ok());
        assert!(
            !click_through(new_hwnd) && !click_through(old_hwnd),
            "Reveal clears click-through once the new window is visible"
        );
        assert!(bar.needs_frame(at(8)));
        assert!(bar.frame(renderer, at(8), elapsed_ms, 0.0).is_ok());
        assert!(
            click_through(old_hwnd),
            "the pointer goes to the new window"
        );
        assert!(!click_through(new_hwnd));
        assert!(!bar.swap.still(), "fading");
        assert!(bar.frame(renderer, at(100), elapsed_ms, 0.0).is_ok());
        assert!(!bar.swap.still());
        assert!(bar.frame(renderer, at(8 + 167), elapsed_ms, 0.0).is_ok());
        assert!(bar.swap.still(), "the old window hid");
        assert_eq!(bar.swap.other(), old);
        old
    }

    /// Made while the recorded window is minimised, before its entrance: it is out at once,
    /// so its entrance never shows it; once in, it fades out and back.
    #[test]
    fn a_bar_away_before_its_entrance_never_shows() {
        let t0 = Instant::now();
        for animate in [true, false] {
            let mut here = Presence::shown_at_once(BAR, animate);
            turn_here(&mut here, true, true, animate, t0);
            assert!(!here.shown());
            assert!(
                here.at(t0 + Duration::from_millis(10)).is_none(),
                "{animate}"
            );
            turn_here(&mut here, false, true, animate, t0);
            assert!(here.shown() && here.at(t0).is_none());
            turn_here(&mut here, true, false, animate, t0);
            assert_eq!(here.running(t0), animate);
        }
    }

    /// The bar by keyboard: Tab, Shift+Tab and the arrows move round the buttons, skipping
    /// the time and a greyed switch; Enter and Space press the focused one, once per press;
    /// Esc gives the focus back. A press on the bar's own surface asks for the focus, a
    /// press on a button never does.
    #[test]
    fn the_bar_by_keyboard_moves_presses_and_gives_back() {
        const TAB: u16 = 0x09;
        const ENTER: u16 = 0x0D;
        const ESC: u16 = 0x1B;
        const SPACE: u16 = 0x20;
        const LEFT: u16 = 0x25;
        const RIGHT: u16 = 0x27;
        let state = bar_state(0, rec_mic(MicState::Blocked));
        let placed = record_bar(ZONE, AREA, 100, &state);
        let bar = placed.translate(-placed.rect.left, -placed.rect.top);

        let k = |vk, shift, ctrl, repeat| key_of(vk, shift, ctrl, repeat);
        assert_eq!(k(TAB, false, false, false), Some(BarKey::Next));
        assert_eq!(k(TAB, true, false, false), Some(BarKey::Previous));
        assert_eq!(k(RIGHT, false, false, true), Some(BarKey::Next));
        assert_eq!(k(LEFT, false, false, false), Some(BarKey::Previous));
        assert_eq!(k(ENTER, false, false, false), Some(BarKey::Press));
        assert_eq!(k(SPACE, false, false, false), Some(BarKey::Press));
        assert_eq!(k(SPACE, false, false, true), None, "held, it presses once");
        assert_eq!(k(ESC, false, false, false), Some(BarKey::Leave));
        assert_eq!(k(TAB, false, true, false), None);
        assert_eq!(k(u16::from(b'P'), false, false, false), None);

        let focus = |id| Some(KeyOutcome::Focus(id));
        assert_eq!(
            on_key(&bar, None, BarKey::Next),
            focus(ControlId::RecSystemSound)
        );
        assert_eq!(
            on_key(&bar, Some(ControlId::RecSystemSound), BarKey::Previous),
            focus(ControlId::RecStop),
            "wraps round"
        );
        assert_eq!(
            on_key(&bar, Some(ControlId::RecSystemSound), BarKey::Next),
            focus(ControlId::RecPause),
            "past the greyed microphone"
        );
        assert_eq!(
            on_key(&bar, Some(ControlId::RecStop), BarKey::Press),
            Some(KeyOutcome::Act(BarAction::Stop))
        );
        assert_eq!(on_key(&bar, None, BarKey::Press), None);
        assert_eq!(
            on_key(&bar, Some(ControlId::RecMicrophone), BarKey::Press),
            None,
            "a greyed switch does nothing"
        );
        assert_eq!(
            on_key(&bar, Some(ControlId::RecPause), BarKey::Leave),
            Some(KeyOutcome::GiveBack)
        );

        let centre = |id| {
            let r = bar
                .controls
                .iter()
                .find(|c| c.id == id)
                .map(|c| c.rect)
                .unwrap_or(bar.rect);
            Point {
                x: (r.left + r.right) / 2,
                y: (r.top + r.bottom) / 2,
            }
        };
        assert!(takes_focus(&bar, centre(ControlId::RecTime)));
        assert!(!takes_focus(&bar, centre(ControlId::RecPause)));
        assert!(!takes_focus(&bar, centre(ControlId::RecMicrophone)));
        let outside = Point {
            x: bar.rect.right + 5,
            y: bar.rect.top,
        };
        assert!(!takes_focus(&bar, outside));
    }

    /// Narrator hears the focused button by Snipping Tool's names, which follow
    /// its state; with no focus, the toolbar itself.
    #[test]
    fn narrator_names_follow_each_button_and_its_state() {
        let mut state = bar_state(0, RecMic::On);
        let name = |s: &RecordBarState, id| described(s, Some(id)).name;
        assert_eq!(name(&state, ControlId::RecPause), "Pause recording");
        assert_eq!(name(&state, ControlId::RecStop), "Stop recording");
        assert_eq!(name(&state, ControlId::RecDiscard), "Discard recording");
        assert_eq!(
            name(&state, ControlId::RecSystemSound),
            "System audio unmuted. Select to mute system audio."
        );
        assert_eq!(
            name(&state, ControlId::RecMicrophone),
            "Microphone unmuted. Select to mute microphone."
        );
        let pause = described(&state, Some(ControlId::RecPause));
        assert_eq!(pause.role, ROLE_SYSTEM_PUSHBUTTON);
        assert_ne!(pause.state & STATE_SYSTEM_FOCUSED, 0);
        let mic = described(&state, Some(ControlId::RecMicrophone));
        assert_eq!(mic.role, ROLE_SYSTEM_CHECKBUTTON);
        assert_ne!(mic.state & STATE_SYSTEM_CHECKED, 0);

        state.paused = true;
        state.system_sound = false;
        state.mic = RecMic::Off;
        assert_eq!(name(&state, ControlId::RecPause), "Resume recording");
        assert_eq!(
            name(&state, ControlId::RecSystemSound),
            "System audio muted. Select to unmute system audio."
        );
        assert_eq!(
            name(&state, ControlId::RecMicrophone),
            "Microphone muted. Select to unmute microphone."
        );
        let off = described(&state, Some(ControlId::RecMicrophone));
        assert_eq!(off.state & STATE_SYSTEM_CHECKED, 0);

        state.mic = RecMic::Unavailable(MIC_BLOCKED);
        let greyed = described(&state, Some(ControlId::RecMicrophone));
        assert_eq!(greyed.name, MIC_BLOCKED);
        assert_ne!(greyed.state & STATE_SYSTEM_UNAVAILABLE.0, 0);

        let bar = described(&state, None);
        assert_eq!(bar.name, snip_render::RECORD_BAR_NAME);
        assert_eq!(bar.role, ROLE_SYSTEM_TOOLBAR);
    }

    /// A pause, a resume and each sound switch are said in Snipping Tool's words
    /// whether the bar has the focus or not; the time and a greyed microphone say
    /// nothing.
    #[test]
    fn state_changes_are_said_in_the_sheets_words() {
        let was = bar_state(1_000, RecMic::Off);
        let said = |now: RecordBarState| state_speech(&was, &now);
        let paused = RecordBarState {
            paused: true,
            ..was
        };
        assert_eq!(said(paused), ["Recording paused"]);
        assert_eq!(state_speech(&paused, &was), ["Recording resumed"]);
        assert_eq!(
            said(RecordBarState {
                system_sound: false,
                ..was
            }),
            ["System audio muted. Select to unmute system audio."]
        );
        let on = RecordBarState {
            mic: RecMic::On,
            ..was
        };
        assert_eq!(said(on), ["Microphone unmuted. Select to mute microphone."]);
        assert_eq!(
            state_speech(&on, &was),
            ["Microphone muted. Select to unmute microphone."]
        );
        assert!(
            said(RecordBarState {
                elapsed_ms: 2_000,
                ..was
            })
            .is_empty()
        );
        assert!(
            said(RecordBarState {
                mic: RecMic::Unavailable(MIC_BLOCKED),
                ..was
            })
            .is_empty()
        );
        assert!(
            state_speech(
                &on,
                &RecordBarState {
                    mic: RecMic::Unavailable(MIC_MISSING),
                    ..was
                }
            )
            .is_empty()
        );
    }

    #[test]
    fn microphone_states_map_to_the_switch() {
        assert_eq!(mic_state(AudioSourceState::Active), MicState::On);
        assert_eq!(
            mic_state(AudioSourceState::Silent(Silent::Blocked)),
            MicState::Blocked
        );
        assert_eq!(rec_mic(MicState::Missing), RecMic::Unavailable(MIC_MISSING));
        assert_eq!(action_of(ControlId::RecTime), None);
        assert_eq!(action_of(ControlId::RecStop), Some(BarAction::Stop));
    }

    #[test]
    fn enter_counting_after_prewarms_invisibly_then_cross_fades_in_place() {
        let renderer = software_renderer();
        let mut bar = hidden_bar(&renderer, ZONE, initial_state(), LIGHT);
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);

        bar.enter_counting_after(Duration::from_millis(195), t0);
        assert!(bar.entered());
        assert!(!bar.on_screen(), "hidden while pre-warming");
        assert!(bar.needs_frame(t0), "needs frame 1 to show invisibly");

        // Frame 1: shows window at alpha 0.0, asks for one more visible-swap-chain paint.
        assert!(bar.frame(&renderer, t0, 0, 0.0).is_ok());
        assert!(bar.shown);
        assert_eq!(bar.placed.alpha, 0);
        assert!(!bar.on_screen());
        assert!(bar.needs_frame(at(4)), "needs frame 2 to prime swap chain");

        // Frame 2: primes visible swap chain while still alpha 0.0, then goes quiet until reveal.
        assert!(bar.frame(&renderer, at(4), 0, 0.0).is_ok());
        assert_eq!(bar.placed.alpha, 0);
        assert!(bar.settled);
        assert!(!bar.needs_frame(at(100)), "quiet while waiting for reveal");
        assert!(bar.needs_frame(at(195)), "wakes at reveal time");

        // At reveal: transitions into in-place cross-fade without sliding or blanking.
        assert!(bar.frame(&renderer, at(195), 0, 0.0).is_ok());
        assert!(bar.on_screen());
        assert!(bar.needs_frame(at(210)));
        assert!(bar.frame(&renderer, at(210), 0, 0.0).is_ok());
        assert!(bar.placed.alpha > 0 && bar.placed.alpha < 255);
        assert_eq!(
            bar.placed.y, bar.origin.y,
            "no vertical slide during handover"
        );

        // Past handover duration: fully opaque and settled in place.
        assert!(bar.frame(&renderer, at(240), 0, 0.0).is_ok());
        assert_eq!(bar.placed.alpha, 255);
        assert_eq!(bar.placed.y, bar.origin.y);
        assert!(bar.morph_reveal.is_none());
    }

    #[test]
    fn morph_reveal_handles_away_restore_leave_and_early_show() {
        let renderer = software_renderer();
        let make = || hidden_bar(&renderer, ZONE, initial_state(), LIGHT);
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);

        // 1. Minimising during MorphReveal::Waiting hides the unrevealed window, then restoring
        //    during the countdown brings the counting bar into view.
        let mut bar = make();
        bar.enter_counting_after(Duration::from_millis(195), t0);
        assert!(!bar.gone(t0), "not gone while waiting to reveal");
        assert!(bar.frame(&renderer, t0, 0, 0.0).is_ok());
        assert!(bar.shown);
        bar.set_away(true, at(50));
        assert!(!bar.shown, "pre-warmed window hidden when away");
        assert!(bar.morph_reveal.is_none());
        assert!(bar.frame(&renderer, at(60), 0, 0.0).is_ok());
        assert!(!bar.shown);
        bar.set_away(false, at(100));
        assert!(bar.needs_frame(at(100)));
        assert!(bar.frame(&renderer, at(100), 0, 0.0).is_ok());
        assert!(
            bar.on_screen(),
            "restoring the window shows the counting bar"
        );

        // 2. Cancelling (leave) during MorphReveal::Waiting hides cleanly and reports gone.
        let mut bar = make();
        bar.enter_counting_after(Duration::from_millis(195), t0);
        assert!(bar.frame(&renderer, t0, 0, 0.0).is_ok());
        assert!(bar.shown);
        bar.leave(at(40));
        assert!(!bar.shown);
        assert!(bar.gone(at(40)));

        // 3. Countdown off + fast prepare: show() during MorphReveal::Waiting enables Pause
        //    without cutting short the morph reveal delay.
        let mut bar = make();
        bar.enter_counting_after(Duration::from_millis(195), t0);
        assert!(bar.frame(&renderer, t0, 0, 0.0).is_ok());
        assert!(bar.frame(&renderer, at(4), 0, 0.0).is_ok());
        bar.show(at(100));
        assert!(!bar.counting, "Pause enabled once recording starts");
        assert!(!bar.on_screen(), "still waiting for morph reveal");
        assert!(bar.needs_frame(at(100)), "repaints pre-warmed swap chain");
        assert!(bar.frame(&renderer, at(100), 0, 0.0).is_ok());
        assert!(!bar.on_screen());
        assert!(bar.frame(&renderer, at(195), 0, 0.0).is_ok());
        assert!(bar.on_screen(), "reveals in place at morph completion");
    }

    #[test]
    fn zero_delay_and_reduced_motion_prime_invisibly_with_single_host() {
        let renderer = software_renderer();
        let state = initial_state();
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);

        // 1. Reduced motion (animate = false): even a delayed reveal primes for 1 frame at
        //    alpha 0, then flips straight to alpha 255 on frame 2 with a single Host window.
        let mut bar = hidden_bar(&renderer, ZONE, state, REDUCED_MOTION);
        bar.enter_counting_after(Duration::from_millis(195), t0);
        assert!(bar.frame(&renderer, t0, 0, 0.0).is_ok());
        assert!(bar.shown);
        assert_eq!(bar.placed.alpha, 0, "frame 1 stays invisible while priming");
        assert!(!bar.on_screen());
        assert_eq!(bar.wins.len(), 1);
        assert!(bar.swap.still());

        assert!(bar.frame(&renderer, at(4), 0, 0.0).is_ok());
        assert!(bar.settled);
        assert!(bar.on_screen());
        assert_eq!(bar.placed.alpha, 255, "frame 2 reveals straight to opaque");
        assert!(bar.morph_reveal.is_none());
        assert_eq!(bar.wins.len(), 1, "no second Host window created on start");
        assert!(bar.swap.still(), "no bar_swap triggered on start");

        // 2. Countdown off (show_primed) with animations on: primes at alpha 0 on frame 1,
        //    then cross-fades in place (zero vertical slide) with a single Host window.
        let mut bar = hidden_bar(&renderer, ZONE, state, DARK);
        bar.show_primed(t0);
        assert!(!bar.counting);
        assert!(bar.frame(&renderer, t0, 0, 0.0).is_ok());
        assert_eq!(bar.placed.alpha, 0);
        assert!(!bar.on_screen());

        assert!(bar.frame(&renderer, at(4), 0, 0.0).is_ok());
        assert!(bar.on_screen());
        assert_eq!(bar.placed.y, bar.origin.y);
        assert!(bar.frame(&renderer, at(20), 0, 0.0).is_ok());
        assert!(bar.placed.alpha > 0 && bar.placed.alpha < 255);
        assert!(bar.frame(&renderer, at(50), 0, 0.0).is_ok());
        assert_eq!(bar.placed.alpha, 255);
        assert_eq!(bar.wins.len(), 1);
        assert!(bar.swap.still());
    }

    #[test]
    fn morph_reveal_follow_and_slot_ticks_keep_full_bar_painted() {
        let renderer = software_renderer();
        let mut zone = Rect {
            left: 200,
            top: 150,
            right: 860,
            bottom: 638,
        };
        let mut bar = hidden_bar(&renderer, zone, initial_state(), DARK);
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);

        // 1. Pre-warm via MorphReveal (195 ms), then reveal into alpha > 0.
        bar.enter_counting_after(Duration::from_millis(195), t0);
        assert!(bar.frame(&renderer, t0, 0, 0.0).is_ok());
        assert!(bar.frame(&renderer, at(4), 0, 0.0).is_ok());
        assert_eq!(bar.placed.alpha, 0);
        assert!(!bar.stale);

        // At reveal start (elapsed = 0): alpha is still 0; at +15 ms alpha rises above 0 and
        // MUST schedule a whole repaint (`stale = true`) now that DWM composes the window.
        assert!(bar.frame(&renderer, at(195), 0, 0.0).is_ok());
        assert_eq!(bar.placed.alpha, 0);
        assert!(bar.frame(&renderer, at(210), 0, 0.0).is_ok());
        assert!(bar.placed.alpha > 0);
        assert!(
            bar.stale,
            "first non-zero alpha frame after MorphReveal must trigger a whole paint"
        );
        assert!(bar.frame(&renderer, at(214), 0, 0.0).is_ok());
        assert!(!bar.stale);
        assert!(bar.frame(&renderer, at(240), 0, 0.0).is_ok());
        assert_eq!(bar.placed.alpha, 255);
        assert!(bar.morph_reveal.is_none());

        // 2. Countdown ends -> recording begins (`show()`).
        bar.show(at(3_000));
        assert!(bar.frame(&renderer, at(3_000), 0, 0.0).is_ok());
        assert!(!bar.stale);

        // 3. Simulate Window-mode Home -> Settings resize glide via repeated `follow()` moves.
        for step in 1..=8u32 {
            zone.right = 860 + (step as i32) * 42;
            zone.bottom = 638 + (step as i32) * 26;
            let t = at(3_100 + u64::from(step) * 16);
            bar.follow(zone, AREA, 100, t);
            assert!(
                bar.frame(&renderer, t, 100 + u64::from(step) * 16, 0.0)
                    .is_ok()
            );
        }

        // Helper: verify the Stop button's accent pill and SystemSound cell (both outside
        // RecTime) have painted opaque/non-transparent pixels in the swap-chain buffer.
        let assert_controls_painted = |bar: &mut ControlBar, label: &str| {
            let stop = bar
                .bar
                .controls
                .iter()
                .find(|c| c.id == ControlId::RecStop)
                .map(|c| c.rect)
                .expect("RecStop control");
            let sound = bar
                .bar
                .controls
                .iter()
                .find(|c| c.id == ControlId::RecSystemSound)
                .map(|c| c.rect)
                .expect("RecSystemSound control");
            let time = bar
                .bar
                .controls
                .iter()
                .find(|c| c.id == ControlId::RecTime)
                .map(|c| c.rect)
                .expect("RecTime control");
            assert!(
                stop.left >= time.right && sound.left >= time.right,
                "controls checked must lie outside RecTime"
            );
            let bmp = bar
                .front_mut()
                .host
                .target_mut()
                .expect("target")
                .read_back()
                .expect("read_back");
            let has_opaque_in = |r: Rect| {
                (r.top..r.bottom).any(|y| {
                    (r.left..r.right)
                        .any(|x| bmp.pixel(x as u32, y as u32).is_some_and(|px| px[3] > 200))
                })
            };
            assert!(
                has_opaque_in(stop),
                "{label}: RecStop accent pill outside RecTime must stay painted"
            );
            assert!(
                has_opaque_in(sound),
                "{label}: RecSystemSound outside RecTime must stay painted"
            );
        };

        // 4. Drive multiple `slot_due` ticks (the clock's seconds: the dot pulses in a layer
        //    of its own) across both buffers of the 2-buffer swap chain; every buffer must
        //    keep all controls outside RecTime painted (never blank).
        for tick in 1..=6u64 {
            let ms = 3_000 + tick * 1_000;
            let t = at(ms);
            assert!(!bar.stale, "tick {tick} runs on the slot_due path");
            assert!(bar.needs_frame(t), "tick {tick} wakes on slot_due");
            assert!(bar.frame(&renderer, t, ms - 3_000, 0.0).is_ok());
            assert_controls_painted(&mut bar, &format!("slot tick {tick}"));
        }
    }

    /// While the recording runs and nothing changes, the bar paints and presents only when
    /// its clock ticks: the dot's pulse runs in its own layer, on the compositor's clock.
    /// Nothing shows: the window stays hidden.
    #[test]
    fn a_running_recording_repaints_the_bar_only_when_the_clock_ticks() {
        use snip_render::DotOpacity;
        let renderer = software_renderer();
        let mut bar = hidden_bar(&renderer, ZONE, initial_state(), DARK);
        let t0 = Instant::now();
        bar.show(t0);
        // The entrance, then three seconds of a still recording, looked at every 4 ms.
        let mut woken = Vec::new();
        for ms in (0..=3_000u64).step_by(4) {
            let t = t0 + Duration::from_millis(ms);
            if !bar.needs_frame(t) {
                continue;
            }
            assert!(bar.frame(&renderer, t, ms, 0.0).is_ok());
            if ms > 600 {
                woken.push(ms);
            }
        }
        assert_eq!(woken, [1_000, 2_000, 3_000], "frames after the entrance");
        assert!(bar.dot_layer, "the dot has its own layer");
        let since = bar.since;
        let shown = bar
            .front_mut()
            .host
            .target_mut()
            .and_then(|t| t.dot_shown());
        assert!(
            matches!(shown, Some(DotOpacity::Pulse { since: s, .. }) if s == since),
            "the dot pulses from the recording's start: {shown:?}"
        );
        // Between two ticks it sleeps until the next one.
        let t = t0 + Duration::from_millis(3_400);
        assert!(!bar.needs_frame(t));
        assert_eq!(bar.next_due(), Some(t0 + Duration::from_millis(4_000)));
    }

    /// The frame that first shows a tooltip asks for one more paint on the next frame (so
    /// its flip-model swap chain does not stay blank after presenting while hidden); after
    /// that repaint it settles. Nothing shows: both windows keep a no-op show hook.
    #[test]
    fn the_frame_that_shows_a_tooltip_asks_for_a_paint_after_it() {
        let renderer = software_renderer();
        let mut bar = hidden_bar(&renderer, ZONE, initial_state(), REDUCED_MOTION);
        let t0 = Instant::now();
        bar.show(t0);
        // Show and settle the bar itself first.
        assert!(bar.frame(&renderer, t0, 0, 0.0).is_ok());
        assert!(bar.frame(&renderer, t0, 0, 0.0).is_ok());
        // Prepare a tooltip layer with a no-op show hook so nothing shows on the desktop.
        let tip_window = Rect {
            left: 0,
            top: 0,
            right: 80,
            bottom: 40,
        };
        let Ok(mut layer) = Layer::new(&renderer, w!("Facet test tooltip"), tip_window) else {
            panic!("no tooltip layer");
        };
        layer.show_window = |_| {};
        bar.tip = Some((
            Tooltip {
                text: "".into(),
                rect: tip_window,
                crumb: None,
            },
            layer,
        ));
        bar.rest = Some((ControlId::RecStop, t0));
        let hover_at = t0 + bar.hover_time;
        assert!(bar.tip_due(hover_at));
        assert!(bar.tip_frame(&renderer, hover_at).is_ok());
        assert!(bar.tip.as_ref().is_some_and(|(_, l)| l.shown()));
        assert!(bar.tip_stale, "one more paint once the tooltip shows");
        assert!(bar.needs_frame(hover_at));
        assert!(bar.tip_frame(&renderer, hover_at).is_ok());
        assert!(!bar.tip_stale);
    }

    /// A bar at rest on its hidden window, a second and a bit into the recording, and when.
    fn resting_bar(renderer: &Renderer) -> (ControlBar, Instant) {
        let mut bar = hidden_bar(renderer, ZONE, initial_state(), DARK);
        let t0 = Instant::now();
        bar.show(t0);
        let mut ms = 0;
        while ms <= 1_100 {
            let t = t0 + Duration::from_millis(ms);
            if bar.needs_frame(t) {
                assert!(bar.frame(renderer, t, ms, 0.0).is_ok());
            }
            ms += 20;
        }
        assert!(!bar.needs_frame(t0 + Duration::from_millis(ms)));
        (bar, t0 + Duration::from_millis(ms))
    }

    /// The pointer goes onto Stop.
    fn hover_stop(bar: &mut ControlBar) {
        let stop = bar.bar.controls.iter().find(|c| c.id == ControlId::RecStop);
        let r = stop.map(|c| c.rect).unwrap_or_default();
        assert!(bar.bar.hover(Some(Point {
            x: (r.left + r.right) / 2,
            y: (r.top + r.bottom) / 2,
        })));
        bar.stale = true;
    }

    /// One frame at `now`, if the bar asks for one: whether it painted.
    fn asked_frame(bar: &mut ControlBar, renderer: &Renderer, now: Instant) -> Option<bool> {
        bar.needs_frame(now).then(|| {
            let due = bar.slot_due;
            assert!(bar.frame(renderer, now, 0, 0.0).is_ok());
            bar.slot_due != due
        })
    }

    /// The bar's entrance ends at a frame that shows it whole and in place.
    #[test]
    fn the_record_bar_comes_to_rest_whole() {
        let renderer = software_renderer();
        snip_render::assert_last_frame_is_settled(
            "the record bar's entrance",
            Duration::from_millis(900),
            &(u8::MAX, true),
            || {
                let mut bar = hidden_bar(&renderer, ZONE, initial_state(), DARK);
                let t0 = Instant::now();
                bar.show(t0);
                (bar, t0)
            },
            |bar, now| {
                asked_frame(bar, &renderer, now)?;
                Some((bar.placed.alpha, bar.placed.y == bar.origin.y))
            },
        );
    }

    /// A button's blend ends at a frame that paints it done, not a step short of it until
    /// the clock's next second.
    #[test]
    fn a_record_bar_button_is_painted_where_its_blend_ends() {
        let renderer = software_renderer();
        snip_render::assert_last_frame_is_settled(
            "the record bar's Stop button",
            Duration::from_millis(600),
            &true,
            || {
                let (mut bar, now) = resting_bar(&renderer);
                hover_stop(&mut bar);
                ((bar, false), now)
            },
            |(bar, settled), now| {
                if asked_frame(bar, &renderer, now)? {
                    *settled = !bar.anims.running(now);
                }
                Some(*settled)
            },
        );
    }

    /// The tooltip's fade in ends at a frame that shows it whole.
    #[test]
    fn the_record_bar_s_tooltip_comes_to_rest_whole() {
        let renderer = software_renderer();
        snip_render::assert_last_frame_is_settled(
            "the record bar's tooltip",
            Duration::from_millis(600),
            &true,
            || {
                let (mut bar, now) = resting_bar(&renderer);
                let window = Rect {
                    left: 0,
                    top: 0,
                    right: 80,
                    bottom: 40,
                };
                let Ok(mut layer) = Layer::new(&renderer, w!("Facet test tooltip"), window) else {
                    panic!("no tooltip layer");
                };
                layer.show_window = |_| {};
                let tip = Tooltip {
                    text: "".into(),
                    rect: window,
                    crumb: None,
                };
                bar.tip = Some((tip, layer));
                bar.rest = now
                    .checked_sub(bar.hover_time)
                    .map(|t| (ControlId::RecStop, t));
                (bar, now)
            },
            |bar, now| {
                asked_frame(bar, &renderer, now)?;
                Some(bar.tip.as_ref().is_some_and(|(_, l)| l.whole()))
            },
        );
    }

    /// "Animation effects" turned off while the bar comes in or a button blends: the next
    /// frame shows it where it goes, not the clock's next second.
    #[test]
    fn effects_off_lands_the_record_bar_at_the_next_frame() {
        let renderer = software_renderer();
        for entrance in [true, false] {
            let (mut bar, t) = if entrance {
                let mut bar = hidden_bar(&renderer, ZONE, initial_state(), DARK);
                let t = Instant::now();
                bar.show(t);
                (bar, t)
            } else {
                let (mut bar, t) = resting_bar(&renderer);
                hover_stop(&mut bar);
                (bar, t)
            };
            for ms in (0..=40).step_by(4) {
                let now = t + Duration::from_millis(ms);
                assert!(bar.frame(&renderer, now, 0, 0.0).is_ok());
            }
            let now = t + Duration::from_millis(44);
            let still_moves = bar.placed.alpha < u8::MAX || bar.anims.running(now);
            assert!(still_moves, "entrance: {entrance}");
            bar.set_animate(false);
            assert!(bar.needs_frame(now), "entrance: {entrance}");
            let due = bar.slot_due;
            assert!(bar.frame(&renderer, now, 0, 0.0).is_ok());
            assert_ne!(bar.slot_due, due, "painted anew, entrance: {entrance}");
            assert_eq!(
                (bar.placed.alpha, bar.placed.y),
                (u8::MAX, bar.origin.y),
                "entrance: {entrance}"
            );
        }
    }
}
