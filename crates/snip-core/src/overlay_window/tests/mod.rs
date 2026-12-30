#![allow(clippy::unwrap_used)]

use snip_draw::Object;
use snip_geometry::{MonitorId, RectF};
use snip_render::tooltip_for;
use snip_text::{
    ALL_REDACTIONS_REMOVED, NOTHING_TO_REDACT, SELECTION_REDACTED, SELECTION_UNREDACTED,
};
use windows::Win32::Foundation::WAIT_OBJECT_0;
use windows::Win32::System::Threading::WaitForSingleObject;
use windows::Win32::UI::WindowsAndMessaging::{WDA_EXCLUDEFROMCAPTURE, WDA_NONE};

use super::fade::{entrance_curve, exit_curve, fades_out, over_opacity};
use super::paint::{marks_times, present_decision};
use super::scan::{centre_of_rect, qr_outline};
use super::*;
use crate::markup::Strip;
use crate::text_actions::{DRAG_TO_SELECT, redacted_rects};

mod access_keys;
mod bar_away;
mod chips;
mod device;
mod extractor;
mod fade;
mod focus;
mod frames;
mod keyboard;
mod loupe;
mod markup;
mod measure;
mod messages;
mod misclick;
mod narrator;
mod nudge;
mod picker;
mod present;
mod readme_stills;
mod record;
mod redact;
mod scan;
mod selection;
mod session_mode;
mod show;
mod strip_cursor;
mod toolbar_keys;
mod zones;

fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
    Rect {
        left,
        top,
        right,
        bottom,
    }
}

fn strip(placed_for: Rect, hidden: bool) -> Strip {
    let layout = Layout::new(vec![Monitor {
        id: MonitorId(1),
        bounds: rect(0, 0, 1920, 1080),
        scale_percent: 100,
        hdr: false,
    }])
    .unwrap();
    let mut m = Markup::new(layout.virtual_bounds(), default_style());
    m.place_toolbar(&layout, placed_for);
    let mut s = m.toolbar.unwrap();
    s.hidden = hidden;
    s
}

const AT: Rect = Rect {
    left: 100,
    top: 100,
    right: 500,
    bottom: 400,
};

const GAME: isize = 0x100;
const OURS: isize = 0x300;

/// Another of snip's windows: a flyout, the toast, the corner card, an editor.
const SNIP: isize = 0x400;

/// The helper can attach the threads but Windows refuses the foreground switch.
struct RefusingForeground {
    reads: std::collections::VecDeque<isize>,
    fallback: isize,
}

impl RefusingForeground {
    fn game() -> Self {
        Self {
            reads: Default::default(),
            fallback: GAME,
        }
    }

    fn switch_during_backoff(other: isize) -> Self {
        Self {
            reads: [GAME; 3].into(),
            fallback: other,
        }
    }
}

impl snip_win::TestForegroundOps for RefusingForeground {
    fn get_foreground(&mut self) -> isize {
        self.reads.pop_front().unwrap_or(self.fallback)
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
    fn sleep(&mut self, _d: Duration) {}
}

/// `watch_step` with `foreground` in front (`OURS` is one of the overlay's windows,
/// `SNIP` another of snip's), and a full-screen check that answers `full_screen` and
/// records that it was asked.
fn step(
    activation: Activation,
    had_focus: bool,
    foreground: isize,
    full_screen: bool,
) -> (WatchStep, bool) {
    step_in(activation, had_focus, foreground, full_screen, false)
}

/// [`step`], `handover` telling whether the shell is handing the foreground back after a
/// shell surface's dismissal.
fn step_in(
    activation: Activation,
    had_focus: bool,
    foreground: isize,
    full_screen: bool,
    handover: bool,
) -> (WatchStep, bool) {
    let shown_over = match activation {
        Activation::Unfocused => GAME,
        Activation::Focused => OURS,
    };
    let mut asked = false;
    let s = watch_step(
        activation,
        had_focus,
        shown_over,
        foreground,
        foreground == OURS,
        foreground == OURS || foreground == SNIP,
        handover,
        || {
            asked = true;
            full_screen.then_some(foreground)
        },
    );
    (s, asked)
}

fn region() -> Region {
    Region::Rect(AT)
}

/// [`present_decision`] with answers `ready` and `displayed`, and which of them were
/// asked: `r` for ready, `d` for displayed.
fn decide(
    shown: bool,
    paced: bool,
    frame_driven: bool,
    taken: bool,
    ready: bool,
    displayed: bool,
) -> (Go, String) {
    let asked = std::cell::RefCell::new(String::new());
    let go = present_decision(
        shown,
        paced,
        frame_driven,
        taken,
        &mut (),
        |_| {
            asked.borrow_mut().push('r');
            ready
        },
        |_| {
            asked.borrow_mut().push('d');
            displayed
        },
    );
    (go, asked.into_inner())
}

// Overlays whose windows stay hidden (`State::test_mode`): what they paint is counted,
// nothing is shown and nothing is captured (the pictures are grey).

fn hidden_overlay(bounds: Rect, animations: bool) -> (Overlay, Layout) {
    hidden_overlay_on(single_monitor(bounds), animations)
}

fn single_monitor(bounds: Rect) -> Layout {
    Layout::new(vec![Monitor {
        id: MonitorId(1),
        bounds,
        scale_percent: 100,
        hdr: false,
    }])
    .unwrap()
}

/// For Core's own tests (`app::tests`), on the overlay Core made.
impl Overlay {
    /// Makes this overlay a hidden test overlay ([`hide_from_the_desktop`]), with Windows'
    /// animations off.
    pub(crate) fn hide_for_tests(&mut self) {
        hide_from_the_desktop(&mut self.state.borrow_mut(), false);
    }

    /// A press of `vk` with no modifiers, as the overlay's window would get it.
    pub(crate) fn press_for_tests(&mut self, vk: u16) -> bool {
        self.state.borrow_mut().on_key(vk, NO_MODS)
    }

    /// Triggers cursor-trap breakout (`promote_to_focused`) from Core's tests, simulating
    /// confirmed foreground ownership from the helper thread.
    pub(crate) fn promote_to_focused_for_tests(&mut self) {
        const TEST_GAME: isize = 0x1111;
        let mut state = self.state.borrow_mut();
        let prev_helper = state.take_foreground_on_helper;
        let prev_fg = state.foreground;
        thread_local! {
            static PROMOTE_FG: Cell<isize> = const { Cell::new(0) };
            static PROMOTE_TARGET: Cell<isize> = const { Cell::new(0) };
            static PROMOTE_GEN: Cell<Option<usize>> = const { Cell::new(None) };
        }
        if let Some(s) = state.session.as_mut()
            && s.shown_over == 0
        {
            s.shown_over = TEST_GAME;
        }
        let bound = state.session.as_ref().map_or(TEST_GAME, |s| s.shown_over);
        PROMOTE_FG.set(bound);
        PROMOTE_TARGET.set(0);
        PROMOTE_GEN.set(None);
        state.foreground = || PROMOTE_FG.get();
        state.take_foreground_on_helper = |req| {
            PROMOTE_TARGET.set(req.hwnd);
            PROMOTE_GEN.set(Some(req.wparam));
            true
        };
        state.promote_to_focused();
        if let Some(generation) = PROMOTE_GEN.take() {
            PROMOTE_FG.set(PROMOTE_TARGET.get());
            state.on_foreground_done(generation, true);
        }
        state.foreground = prev_fg;
        state.take_foreground_on_helper = prev_helper;
    }

    /// The open capture bar's Snip and Record switch: `None` without one, else whether it
    /// is on its Record side.
    pub(crate) fn video_switch_for_tests(&self) -> Option<bool> {
        let state = self.state.borrow();
        let s = state.session.as_ref()?;
        s.bar
            .controls
            .iter()
            .find(|c| c.id == ControlId::Video)
            .map(|c| c.state == ControlState::Checked)
    }

    /// Installs test foreground and helper-dispatch hooks on the overlay for `app.rs` tests.
    pub(crate) fn set_foreground_hooks_for_tests(
        &mut self,
        foreground: fn() -> isize,
        take_foreground_on_helper: fn(snip_win::ForegroundRequest) -> bool,
    ) {
        let mut state = self.state.borrow_mut();
        state.foreground = foreground;
        state.take_foreground_on_helper = take_foreground_on_helper;
    }

    /// Delivers a simulated helper completion reply (`WM_OVERLAY_FOREGROUND`) in `app.rs` tests.
    pub(crate) fn finish_foreground_for_tests(&mut self, generation: usize, set: bool) {
        self.state.borrow_mut().on_foreground_done(generation, set);
    }

    /// The open session's `full_screen_game` field, for `app.rs` caller tests.
    pub(crate) fn full_screen_game_for_tests(&self) -> Option<Option<Rect>> {
        self.state
            .borrow()
            .session
            .as_ref()
            .and_then(|s| s.full_screen_game)
    }

    /// The open session's `full_screen_app` (quiet-game recording) field, for `app.rs` caller tests.
    pub(crate) fn full_screen_app_for_tests(&self) -> Option<Option<Rect>> {
        self.state
            .borrow()
            .session
            .as_ref()
            .and_then(|s| s.full_screen_app)
    }

    /// Installs a test `full_screen_check` hook on the overlay for `app.rs` caller tests.
    pub(crate) fn set_full_screen_check_for_tests(&mut self, check: fn() -> Option<isize>) {
        self.state.borrow_mut().full_screen_check = check;
    }

    /// Closes an open test overlay immediately.
    pub(crate) fn close_for_tests(&mut self) {
        self.state.borrow_mut().close();
    }
}

/// [`hidden_overlay`] over the monitors of `layout`.
fn hidden_overlay_on(layout: Layout, animations: bool) -> (Overlay, Layout) {
    let overlay = Overlay::prepare(&layout).unwrap();
    hide_from_the_desktop(&mut overlay.state.borrow_mut(), animations);
    (overlay, layout)
}

/// Makes `state` a test overlay's: its windows never show, and it reads nothing of the
/// desktop the user works on.
fn hide_from_the_desktop(state: &mut State, animations: bool) {
    state.test_mode = true;
    state.animations_override = Some(animations);
    // The demo switch off, whatever the environment says.
    state.show_chrome = false;
    // Never the real pointer: a drag's frames go by the moves the test makes.
    state.pointer_now = || None;
    // Nor is it ever moved: a nudge's move is recorded ([`CURSOR_MOVED`]).
    state.move_cursor = record_cursor_move;
    state.move_history = |_, history| history.clear();
    state.message_time = || 0;
    // Nor the real keyboard's Ctrl: a test holds it with [`CTRL_HELD`].
    state.ctrl_now = || CTRL_HELD.get();
    state.copy_text = |text, reply| reply(record_copy(text));
    state.open_address = record_open;
    // Frames as their signals come: the compositor's timing is the real display's.
    state.latch.timer = None;
    // The lens's moments come when a test says ([`State::on_loupe_timer`]), not in the
    // frames' waits.
    state.lens_clock = None;
    // The watch timer still runs. No foreground window (a switch under way) keeps the
    // overlay as it is, on an input desktop the user has, with no full-screen program.
    state.foreground = || 0;
    state.desktop_check = || true;
    state.full_screen_check = || None;
    state.take_foreground = |_| true;
    // Nor the helper thread's switch: refused, so the show takes it with the stub above.
    state.take_foreground_on_helper = |_| false;
    // Nor the thread's real queue: no input waits unless a test says so.
    state.input_waiting = || false;
    // Nor the thread's real focus.
    state.focus_now = || 0;
    state.set_focus = |_| {};
    state.restore_foreground = |_| {};
    state.restore_foreground_on_helper = |_| true;
    state.hand_back = |_, _, _| {};
    state.free_clip = || {};
    // The warm-up's show and hide are recorded, never made.
    state.place = record_place;
    // As if shown: the marks come with the first frame.
    state.shown_check = |_| true;
    // Their frame's drawing waited for as long as it takes: a graphics card busy with other
    // tests must not hold them back for a later turn.
    state.frame_drawn = |t| {
        let limit = Duration::from_secs(10);
        t.wait_for_drawn(limit)
            .unwrap_or_else(|| t.wait_for_gpu(limit))
    };
}

thread_local! {
    /// Where the test overlay last moved the pointer to ([`State::move_cursor`]).
    static CURSOR_MOVED: Cell<Option<Point>> = const { Cell::new(None) };
    /// Whether Ctrl is held, as the test overlay reads it ([`State::ctrl_now`]).
    static CTRL_HELD: Cell<bool> = const { Cell::new(false) };
}

/// The test overlay's [`State::move_cursor`]: records where, and moves nothing.
fn record_cursor_move(p: Point) {
    CURSOR_MOVED.set(Some(p));
}

thread_local! {
    /// The windows [`State::place`] was asked to place.
    static PLACED: RefCell<Vec<HWND>> = const { RefCell::new(Vec::new()) };
}

/// The test overlay's [`State::place`]: records the window, and shows nothing.
fn record_place(hwnd: HWND, _at: Rect, _flags: SET_WINDOW_POS_FLAGS) -> bool {
    PLACED.with(|p| p.borrow_mut().push(hwnd));
    true
}

fn cloaked(hwnd: HWND) -> bool {
    let mut value = 0u32;
    // SAFETY: our own window; DWMWA_CLOAKED writes one DWORD, passed with its size.
    let read = unsafe {
        windows::Win32::Graphics::Dwm::DwmGetWindowAttribute(
            hwnd,
            windows::Win32::Graphics::Dwm::DWMWA_CLOAKED,
            (&raw mut value).cast(),
            size_of::<u32>() as u32,
        )
    };
    read.is_ok() && value != 0
}

fn affinity(hwnd: HWND) -> u32 {
    let mut value = u32::MAX;
    // SAFETY: our own window; `value` is a live local.
    let _ = unsafe {
        windows::Win32::UI::WindowsAndMessaging::GetWindowDisplayAffinity(hwnd, &mut value)
    };
    value
}

fn has(flags: SET_WINDOW_POS_FLAGS, flag: SET_WINDOW_POS_FLAGS) -> bool {
    flags.0 & flag.0 == flag.0
}

/// Two software pictures that change only when their monitor is waited for.
fn pending_displays() -> (Layout, Frozen) {
    let left = rect(-96, 0, 0, 64);
    let right = left.translate(96, 0);
    let layout = Layout::new(vec![
        Monitor {
            id: MonitorId(1),
            bounds: left,
            scale_percent: 100,
            hdr: false,
        },
        Monitor {
            id: MonitorId(2),
            bounds: right,
            scale_percent: 150,
            hdr: false,
        },
    ])
    .unwrap();
    let renderer = Renderer::new(Backend::Software).unwrap();
    let mut dirty = snip_geometry::Bitmap::new(left.size());
    dirty.bgra.fill(255);
    let mut frozen =
        Frozen::from_pictures(&renderer.device(), &layout, &[dirty.clone(), dirty.clone()])
            .unwrap();
    for (index, shade) in [42, 84].into_iter().enumerate() {
        let mut clean = dirty.clone();
        for pixel in clean.bgra.as_chunks_mut::<4>().0 {
            pixel[..3].fill(shade);
        }
        frozen.clean_when_waited_for(index, clean).unwrap();
    }
    (layout, frozen)
}

fn grey_frozen(overlay: &mut Overlay, layout: &Layout) -> Frozen {
    let device = overlay.device().unwrap();
    let pictures: Vec<snip_geometry::Bitmap> = layout
        .monitors()
        .iter()
        .map(|m| {
            let mut b = snip_geometry::Bitmap::new(m.bounds.size());
            b.bgra.fill(0x80);
            b
        })
        .collect();
    Frozen::from_pictures(&device, layout, &pictures).unwrap()
}

#[track_caller]
fn show_grey(overlay: &mut Overlay, layout: &Layout, mode: Mode, quick_markup: bool) {
    let frozen = grey_frozen(overlay, layout);
    overlay
        .show(frozen, Vec::new(), mode, quick_markup)
        .unwrap();
}

#[track_caller]
fn show_grey_rectangle(
    overlay: &mut Overlay,
    layout: &Layout,
    quick_markup: bool,
    activation: Activation,
) {
    let frozen = grey_frozen(overlay, layout);
    overlay
        .show_with(
            frozen,
            Vec::new(),
            Mode::Rectangle,
            quick_markup,
            activation,
        )
        .unwrap();
}

fn paints(overlay: &Overlay) -> u64 {
    overlay.state.borrow().paints
}

fn stage(overlay: &Overlay) -> Option<Stage> {
    overlay.state.borrow().session.as_ref().map(|s| s.stage)
}

/// One turn of the app's loop: the messages (the fade's timer among them), then a frame
/// for each window that asks for one, as if its display had taken the last.
fn turn(overlay: &mut Overlay) {
    use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW};
    let mut msg = MSG::default();
    // SAFETY: `msg` is a live local; messages of this thread only.
    while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
        // SAFETY: `msg` came from PeekMessageW.
        unsafe {
            DispatchMessageW(&msg);
        }
    }
    if let Some(waits) = overlay.frame_waits() {
        for h in waits {
            overlay.on_frame(Some(h));
        }
    }
}

/// Runs the loop for `limit` at most, until `done`.
fn run_until(overlay: &mut Overlay, limit: Duration, done: impl Fn(&Overlay) -> bool) -> bool {
    let end = Instant::now() + limit;
    while Instant::now() < end {
        turn(overlay);
        if done(overlay) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    done(overlay)
}

fn at(x: i32, y: i32) -> Point {
    Point { x, y }
}

/// Turns of the loop until no window waits for a frame; fails after 5 s, which only a stuck
/// one takes (a busy graphics card went past 1 s). A held press keeps asking for frames: one
/// [`turn`] paints its next.
#[track_caller]
fn settle_frames(overlay: &mut Overlay) {
    let settled = run_until(overlay, Duration::from_secs(5), |o| {
        o.frame_waits().is_none()
    });
    assert!(settled, "frames still wanted after 5 s");
}

/// Ends the compositor's fades under way now, as their timer does at their end.
fn end_fades(overlay: &mut Overlay) {
    let mut state = overlay.state.borrow_mut();
    state.fade_end = Some(Instant::now());
    state.on_fade_timer();
}

/// The one window's pacing signal (the hidden overlays have one monitor).
fn pacer_signal(overlay: &Overlay) -> HANDLE {
    overlay.state.borrow().windows[0]
        .pacer()
        .frame_waitable()
        .unwrap()
}

/// As if the window's last frame had not reached the display yet: no signal waits, and
/// none was taken.
fn still_showing_its_last_frame(overlay: &Overlay) {
    let h = pacer_signal(overlay);
    // SAFETY: a live handle owned by the window's target; a zero timeout never blocks.
    while unsafe { WaitForSingleObject(h, 0) } == WAIT_OBJECT_0 {}
    overlay.state.borrow_mut().windows[0].signal_taken = false;
}

fn copied(overlay: &mut Overlay) -> Option<Region> {
    match overlay.take_result() {
        Some((OverlayResult::Copy(r, _), _)) => Some(r),
        _ => None,
    }
}

/// The selected rectangle, the bounds the strip is placed for (`None` without a strip),
/// and whether a press is under way.
fn selection_and_strip(overlay: &Overlay) -> (Option<Region>, Option<Rect>, bool) {
    let state = overlay.state.borrow();
    let s = state.session.as_ref().unwrap();
    let strip = s
        .markup
        .toolbar
        .as_ref()
        .filter(|st| !st.hidden)
        .map(|st| st.placed_for);
    (s.selection.region().cloned(), strip, s.press.is_some())
}

// Quick markup on the overlay.

/// A hidden overlay in Rectangle mode with Quick markup on, a selection from 200,200
/// to 800,600 and the pen chosen on its toolbar.
fn overlay_with_the_pen() -> (Overlay, Layout) {
    let bounds = rect(0, 0, 1280, 720);
    let (mut overlay, layout) = hidden_overlay(bounds, false);
    show_grey(&mut overlay, &layout, Mode::Rectangle, true);
    settle_frames(&mut overlay);
    pointer_drag(&overlay, at(200, 200), at(800, 600));
    settle_frames(&mut overlay);
    click_button(&mut overlay, ControlId::Pen);
    assert_eq!(tool_of(&overlay), snip_draw::Tool::Pen);
    settle_frames(&mut overlay);
    (overlay, layout)
}

fn objects(overlay: &Overlay) -> usize {
    let state = overlay.state.borrow();
    state.session.as_ref().unwrap().markup.doc.objects().count()
}

const NO_MODS: Mods = Mods {
    ctrl: false,
    shift: false,
    alt: false,
};

const CTRL: Mods = Mods {
    ctrl: true,
    shift: false,
    alt: false,
};

const SHIFT: Mods = Mods {
    ctrl: false,
    shift: true,
    alt: false,
};

const ALT: Mods = Mods {
    ctrl: false,
    shift: false,
    alt: true,
};

// Access keys: the capture bar's and the toolbar's.

/// Alt pressed and released with nothing between.
fn alt_tap(overlay: &Overlay) {
    let mut state = overlay.state.borrow_mut();
    state.on_alt_down(false);
    state.on_alt_up();
}

/// A key pressed with `mods`, Alt held through it when `mods.alt`.
fn key(overlay: &Overlay, vk: u16, mods: Mods) -> bool {
    let mut state = overlay.state.borrow_mut();
    if mods.alt {
        state.on_alt_down(false);
    }
    let used = state.on_key(vk, mods);
    if mods.alt {
        state.on_alt_up();
    }
    used
}

fn hooked_key(vk: u16, mods: Mods) -> snip_win::OverlayKey {
    snip_win::OverlayKey {
        vk,
        ctrl: mods.ctrl,
        ctrl_used: false,
        shift: mods.shift,
        alt: mods.alt,
    }
}

/// A press, one move and a release, without a frame between them.
fn pointer_drag(overlay: &Overlay, from: Point, to: Point) {
    overlay.state.borrow_mut().on_down(from);
    overlay.state.borrow_mut().on_move(to, true);
    overlay.state.borrow_mut().on_up(to);
}

/// The letters of the key tips shown.
fn tips(overlay: &Overlay) -> Option<Vec<&'static str>> {
    let state = overlay.state.borrow();
    let s = state.session.as_ref()?;
    s.access
        .shown
        .as_ref()
        .map(|t| t.tips.iter().map(|t| t.keys).collect())
}

/// A pen line from 300,300 to 500,300 inside [`overlay_with_the_pen`]'s selection.
fn draw_a_line(overlay: &mut Overlay) {
    pointer_drag(overlay, at(300, 300), at(500, 300));
    settle_frames(overlay);
    assert_eq!(objects(overlay), 1);
}

/// The selection, the number of objects and whether Undo has something to undo.
fn drawing_state(overlay: &Overlay) -> (Option<Region>, usize, bool) {
    let state = overlay.state.borrow();
    let s = state.session.as_ref().unwrap();
    (
        s.selection.region().cloned(),
        s.markup.doc.objects().count(),
        s.markup.doc.can_undo(),
    )
}

fn hint_shown(overlay: &Overlay) -> bool {
    let state = overlay.state.borrow();
    state.session.as_ref().unwrap().hint.is_some()
}

fn flashing(overlay: &Overlay) -> bool {
    let state = overlay.state.borrow();
    let s = state.session.as_ref().unwrap();
    s.motion.motion(Instant::now()).border_flash.is_some()
}

/// The text of the hint beside the pointer, if one shows.
fn hint_text(overlay: &Overlay) -> Option<String> {
    let state = overlay.state.borrow();
    let s = state.session.as_ref().unwrap();
    s.hint.as_ref().map(|(t, _)| t.text.to_string())
}

/// What the toast beside a bar says, if one shows (a message while the overlay stays).
fn toast_says(overlay: &Overlay) -> Option<String> {
    let state = overlay.state.borrow();
    let s = state.session.as_ref().unwrap();
    s.toast.as_ref().map(|t| t.text.to_string())
}

/// The kind of the toast beside a bar, if one shows.
fn toast_kind(overlay: &Overlay) -> Option<snip_render::ToastKind> {
    let state = overlay.state.borrow();
    let s = state.session.as_ref().unwrap();
    s.toast.as_ref().map(|t| t.kind)
}

/// `status` as a toast says it.
fn as_toast(status: &str) -> String {
    crate::text_actions::message_text(status.to_owned().into()).into_owned()
}

/// The centre of toolbar button `id`.
fn toolbar_button(overlay: &Overlay, id: ControlId) -> Point {
    let state = overlay.state.borrow();
    let bar = state
        .session
        .as_ref()
        .unwrap()
        .markup
        .shown_toolbar()
        .unwrap();
    let r = bar.controls.iter().find(|c| c.id == id).unwrap().rect;
    at((r.left + r.right) / 2, (r.top + r.bottom) / 2)
}

fn tool_of(overlay: &Overlay) -> snip_draw::Tool {
    overlay
        .state
        .borrow()
        .session
        .as_ref()
        .unwrap()
        .markup
        .tools
        .tool()
}

/// The centre of the capture bar's (or the picker bar's) `id`, or of its open menu's.
fn bar_point(overlay: &Overlay, id: ControlId) -> Point {
    let state = overlay.state.borrow();
    let bar = &state.session.as_ref().unwrap().bar;
    let r = bar
        .controls
        .iter()
        .chain(bar.menu.items.iter().filter(|_| bar.menu.open))
        .find(|c| c.id == id)
        .unwrap()
        .rect;
    at((r.left + r.right) / 2, (r.top + r.bottom) / 2)
}

fn click_at(overlay: &mut Overlay, p: Point) {
    overlay.state.borrow_mut().on_move(p, false);
    overlay.state.borrow_mut().on_down(p);
    overlay.state.borrow_mut().on_up(p);
}

thread_local! {
    /// What "Copy on click" put on the (stand-in) clipboard on this test's thread.
    static COPIED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The tests' clipboard: never the real one.
fn record_copy(text: &str) -> bool {
    COPIED.with(|c| c.borrow_mut().push(text.to_owned()));
    true
}

/// What "Copy on click" copied since last asked.
fn copied_on_click() -> Vec<String> {
    COPIED.with(|c| std::mem::take(&mut *c.borrow_mut()))
}

// Scan text on the overlay. The recogniser is a stand-in: it keeps
// the jobs, and each test hands the overlay the result it wants.

thread_local! {
    /// The jobs the stand-in recogniser was given, on this test's thread.
    static TEXT_JOBS: std::cell::RefCell<Vec<snip_ocr::Job>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

fn keep_job(job: snip_ocr::Job, _done: snip_ocr::Deliver) -> bool {
    TEXT_JOBS.with(|j| j.borrow_mut().push(job));
    true
}

fn take_jobs() -> Vec<snip_ocr::Job> {
    TEXT_JOBS.with(|j| std::mem::take(&mut *j.borrow_mut()))
}

/// A hidden overlay in `mode` with Quick markup and text on (the stand-in recogniser),
/// and `shape` drawn as its selection: a rectangle from the first point to the last,
/// or a freeform shape through them all.
fn overlay_with_text(mode: Mode, shape: &[Point]) -> Overlay {
    overlay_with_text_animated(mode, shape, false, false)
}

/// [`overlay_with_text`], with Windows' "Animation effects" as `animations`.
fn overlay_with_text_animated(
    mode: Mode,
    shape: &[Point],
    animations: bool,
    present_immediate: bool,
) -> Overlay {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), animations);
    {
        let mut state = overlay.state.borrow_mut();
        state.present_immediate = present_immediate;
        state.text = TextActions::with_submit(true, keep_job);
        state.text_sink = Some(TextSink::new(|_| {}));
    }
    show_grey(&mut overlay, &layout, mode, true);
    settle_frames(&mut overlay);
    overlay.state.borrow_mut().on_down(shape[0]);
    for p in &shape[1..] {
        overlay.state.borrow_mut().on_move(*p, true);
    }
    overlay.state.borrow_mut().on_up(shape[shape.len() - 1]);
    settle_frames(&mut overlay);
    take_jobs();
    overlay
}

/// [`overlay_with_text`] with a rectangle from 200,200 to 800,600.
fn overlay_with_a_rectangle() -> Overlay {
    overlay_with_text(Mode::Rectangle, &[at(200, 200), at(800, 600)])
}

fn click_button(overlay: &mut Overlay, id: ControlId) {
    let p = toolbar_button(overlay, id);
    overlay.state.borrow_mut().on_down(p);
    overlay.state.borrow_mut().on_up(p);
}

/// Clicks Scan text and turns the loop until the selection's pixels have gone to the
/// recogniser: its job.
fn scan(overlay: &mut Overlay) -> snip_ocr::Job {
    click_button(overlay, ControlId::ScanText);
    let end = Instant::now() + Duration::from_secs(2);
    loop {
        overlay.poll_text();
        turn(overlay);
        if let Some(job) = take_jobs().pop() {
            return job;
        }
        assert!(Instant::now() < end, "the scan's pixels never came back");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Words in the read picture's pixels, one line, each 50 by 20 at `(x, y)`.
fn words_at(words: &[(&str, f32, f32)]) -> snip_text::Recognised {
    snip_text::Recognised {
        lines: vec![snip_text::Line {
            words: words
                .iter()
                .map(|&(text, x, y)| snip_text::Word {
                    text: text.to_owned(),
                    height: None,
                    rect: snip_geometry::RectF {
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

/// The recogniser's answer to `job`: `words`, no QR code.
fn answer(overlay: &mut Overlay, job: &snip_ocr::Job, words: snip_text::Recognised) {
    overlay.text_done(snip_ocr::Done {
        token: job.token,
        text: Ok(words),
        qr: Vec::new(),
    });
}

/// "Hello" and "world" side by side near the top-left of the selection.
fn hello_world() -> snip_text::Recognised {
    words_at(&[("Hello", 10.0, 10.0), ("world", 70.0, 10.0)])
}

fn scan_text_on(overlay: &Overlay) -> bool {
    let state = overlay.state.borrow();
    state.session.as_ref().unwrap().markup.scan_text_on()
}

// QR chips and the text menu.

thread_local! {
    /// What the chips handed to Windows (the stand-in) on this test's thread.
    static OPENED: std::cell::RefCell<Vec<String>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// The tests' stand-in for handing an address to Windows: nothing ever opens.
fn record_open(address: &str) -> bool {
    OPENED.with(|o| o.borrow_mut().push(address.to_owned()));
    true
}

fn centre_of(r: Rect) -> Point {
    at((r.left + r.right) / 2, (r.top + r.bottom) / 2)
}

/// The flyout open, its kind and its items.
fn menu_of(overlay: &Overlay) -> Option<(snip_render::FlyoutKind, Vec<ControlId>)> {
    let state = overlay.state.borrow();
    let f = state.session.as_ref()?.markup.flyout.as_ref()?;
    Some((f.kind, f.controls.iter().map(|c| c.id).collect()))
}

/// Clicks the open text menu's `item`.
fn click_menu(overlay: &mut Overlay, item: snip_render::TextMenuItem) {
    let p = {
        let state = overlay.state.borrow();
        let f = state
            .session
            .as_ref()
            .unwrap()
            .markup
            .flyout
            .as_ref()
            .unwrap();
        let c = f
            .controls
            .iter()
            .find(|c| c.id == ControlId::TextMenu(item));
        centre_of(c.unwrap().rect)
    };
    click_at(overlay, p);
}

/// Turns the loop until the selection's pixels have gone to the recogniser: its job.
fn wait_for_job(overlay: &mut Overlay) -> snip_ocr::Job {
    let end = Instant::now() + Duration::from_secs(2);
    loop {
        overlay.poll_text();
        turn(overlay);
        if let Some(job) = take_jobs().pop() {
            return job;
        }
        assert!(Instant::now() < end, "the scan's pixels never came back");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// The drawing's redactions, in virtual-desktop pixels.
fn redactions_of(overlay: &Overlay) -> Vec<RectF> {
    let state = overlay.state.borrow();
    let doc = &state.session.as_ref().unwrap().markup.doc;
    redacted_rects(doc, Point { x: 0, y: 0 })
}

/// "Mail" and an email address side by side near the top-left of the selection.
fn mail_words() -> snip_text::Recognised {
    words_at(&[("Mail", 10.0, 10.0), ("anna@example.com", 70.0, 10.0)])
}
