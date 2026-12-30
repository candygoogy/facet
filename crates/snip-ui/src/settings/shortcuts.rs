//! Shortcuts: a summary card with the screenshot key as big keycaps and where it stands;
//! each key as keycaps with the switch that takes it over from Windows, and Reset (↶)
//! once it differs from its default; PrtScn with its dependent switch; "Always use this
//! tool for Win+Shift+S" with where it stands; "Reset all shortcuts" at the foot; and a
//! card for each key Core could not register or that two settings share.
//!
//! A key is changed by clicking its caps and pressing the new shortcut ([`Recorder`]); the
//! caps turn into a listening field meanwhile, and its ✕ (or Esc) cancels, writing nothing.
//! While it
//! listens, the recorder takes the whole keyboard through a hook of snip-ui's own
//! ([`snip_win::KeyCapture`]), which runs before Core's hook and Windows' own shortcuts: a
//! window alone never sees Win+Shift+S (Windows opens its Snipping Tool) nor PrtScn's
//! key-down, and Core would act on the keys it holds. So Core is not paused meanwhile, and
//! no Windows setting changes. Listening stops at the first shortcut, at Esc (old value
//! kept), at Backspace (an extra key removed; a main key kept), on a second click, and
//! when the window stops being the active one. A recorded key and a reset take the same
//! path to the file (`Model::apply_shortcut`).

use std::rc::Rc;
use std::time::Duration;

use async_channel::{Sender, unbounded};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    Animation, AnimationExt as _, AnyElement, App, Context, ElementId, Entity,
    InteractiveElement as _, IntoElement, ParentElement as _, RenderOnce, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use snip_geometry::design::menu::SLIDE;
use snip_ipc::Always;
use snip_settings::{Key, Settings, Shortcut};
use snip_win::screenclip::DEFAULT_APPS_PAGE;
use tracing::warn;

use super::{Model, open_off_thread, setting_selector, switch, switch_card, switch_card_disabled};
use crate::home::NOT_RUNNING_TITLE;
use crate::theme::{RADIUS_CONTROL, palette};
use crate::widgets::card::{
    CARD_GAP, CardGroup, HeroState, SettingsCard, SummaryCard, section_header,
};
use crate::widgets::controls::{ButtonKind, PushButton, focus_ring, keyed_focus, shows_focus};
use crate::widgets::icon::glyph;
use crate::widgets::info_bar::{InfoBar, Problem, Severity};
use crate::widgets::keycaps::{Keycaps, ListeningField, keys_of, keys_of_shortcut};
use crate::widgets::motion::{
    Fold, InlineReveal, REVEAL, drop_in, faded, glide, hover_state, kept, set_hover, transition,
};
use crate::widgets::shortcut_recorder::{Recorder, RecorderEvent, RecorderState, conflicts};

/// How long a line that appears takes to fade in.
const FADE_IN: Duration = crate::widgets::motion::FAST;
/// The PrtScn take-over's title: `SettingTitle_PrintScreenBehavior`, with snip in Snipping
/// Tool's place.
pub(crate) const PRINT_SCREEN_TITLE: &str = "Use the Print screen key to open Facet";
/// Its description.
pub(crate) const PRINT_SCREEN_DESCRIPTION: &str =
    "Over administrator windows, Windows copies the whole screen";
/// The Alt+PrtScn take-over's title.
pub(crate) const WINDOW_KEY_TITLE: &str = "Alt + PrtScn takes the active window";
/// Its description.
pub(crate) const WINDOW_KEY_DESCRIPTION: &str =
    "Captures through Facet at once. Off leaves it to Windows";
/// Segoe Fluent Icons glyph (`WindowSnipping`), matching the capture bar's Window mode.
const WINDOW_KEY_ICON: &str = "\u{F7ED}";
/// Alt+PrtScn, as taken when `[shortcuts] take_window_key` is on.
const ALT_PRINT_SCREEN: Shortcut = Shortcut {
    ctrl: false,
    alt: true,
    shift: false,
    win: false,
    key: Key::PrintScreen,
};
/// How long new keys take to drop into place, faded in on the way ([`drop_in`]).
const KEYS_IN: Duration = crate::widgets::motion::FAST;

/// Starts listening to keys for the recorder, each sent on the channel; the result stops it
/// when ended or dropped. Swapped in tests, which must never take the user's keyboard.
pub type KeySource = Rc<dyn Fn(Sender<RecorderEvent>) -> Result<Box<dyn Listening>, String>>;

/// Keys being listened to for the recorder.
pub trait Listening {
    /// Stops listening (the keys still held may come up first).
    fn end(self: Box<Self>);
}

struct Keyboard(snip_win::KeyCapture);

impl Listening for Keyboard {
    fn end(self: Box<Self>) {
        self.0.end();
    }
}

/// The real keyboard, through snip-ui's own hook.
pub(super) fn keyboard() -> KeySource {
    Rc::new(|keys| {
        snip_win::KeyCapture::start(move |vk, down| {
            let event = if down {
                RecorderEvent::KeyDown(vk)
            } else {
                RecorderEvent::KeyUp(vk)
            };
            let _ = keys.try_send(event);
        })
        .map(|capture| Box::new(Keyboard(capture)) as Box<dyn Listening>)
        .map_err(|e| e.to_string())
    })
}

/// A take-over switch: its lookup key, its getter and its setter.
pub(crate) type TakeSwitch = (&'static str, fn(&Settings) -> bool, fn(&mut Settings, bool));

/// A shortcut setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Which {
    Screenshot,
    Record,
    TextExtractor,
    ColorPicker,
    PinClipboard,
    ExtraScreenshot,
    ExtraRecord,
}

impl Which {
    /// Every shortcut setting, in the page's order.
    pub(crate) const ALL: [Which; 7] = [
        Which::Screenshot,
        Which::Record,
        Which::TextExtractor,
        Which::ColorPicker,
        Which::PinClipboard,
        Which::ExtraScreenshot,
        Which::ExtraRecord,
    ];

    /// The shortcuts the page shows: the recording ones only while recording is on, Pin
    /// from clipboard's only while Pin to screen is on.
    fn shown(s: &Settings) -> impl Iterator<Item = Which> + use<> {
        let recording = s.recording_offered();
        let pins = s.screenshots.pins;
        Which::ALL.into_iter().filter(move |w| match w {
            Which::Record | Which::ExtraRecord => recording,
            Which::PinClipboard => pins,
            _ => true,
        })
    }

    /// The card's glyph.
    fn icon(self) -> &'static str {
        match self {
            Which::Screenshot => glyph::CAMERA,
            Which::Record => glyph::VIDEO,
            Which::TextExtractor => glyph::FONT,
            Which::ColorPicker => glyph::EYEDROPPER,
            Which::PinClipboard => glyph::PIN,
            Which::ExtraScreenshot | Which::ExtraRecord => glyph::ADD,
        }
    }

    /// The key's name in the settings file, as [`conflicts`] names it.
    fn name(self) -> &'static str {
        match self {
            Which::Screenshot => "screenshot",
            Which::Record => "record",
            Which::TextExtractor => "text_extractor",
            Which::ColorPicker => "color_picker",
            Which::PinClipboard => "pin_clipboard",
            Which::ExtraScreenshot => "extra_screenshot",
            Which::ExtraRecord => "extra_record",
        }
    }

    /// The control's lookup key.
    fn key(self) -> &'static str {
        match self {
            Which::Screenshot => "shortcuts.screenshot",
            Which::Record => "shortcuts.record",
            Which::TextExtractor => "shortcuts.text_extractor",
            Which::ColorPicker => "shortcuts.color_picker",
            Which::PinClipboard => "shortcuts.pin_clipboard",
            Which::ExtraScreenshot => "shortcuts.extra_screenshot",
            Which::ExtraRecord => "shortcuts.extra_record",
        }
    }

    pub(crate) fn title(self) -> &'static str {
        match self {
            Which::Screenshot => "Screenshot shortcut",
            Which::Record => "Recording shortcut",
            Which::TextExtractor => "Text extractor shortcut",
            Which::ColorPicker => "Colour picker shortcut",
            Which::PinClipboard => "Pin from clipboard shortcut",
            Which::ExtraScreenshot => "Extra screenshot shortcut",
            Which::ExtraRecord => "Extra recording shortcut",
        }
    }

    /// Accessible label of the clickable keycaps button.
    fn change_label(self) -> &'static str {
        match self {
            Which::Screenshot => "Change the Screenshot shortcut",
            Which::Record => "Change the Recording shortcut",
            Which::TextExtractor => "Change the Text extractor shortcut",
            Which::ColorPicker => "Change the Colour picker shortcut",
            Which::PinClipboard => "Change the Pin from clipboard shortcut",
            Which::ExtraScreenshot => "Change the Extra screenshot shortcut",
            Which::ExtraRecord => "Change the Extra recording shortcut",
        }
    }

    /// Default shortcut for this slot, matching [`Settings::default`].
    const fn default_shortcut(self) -> Option<Shortcut> {
        const fn win_shift(letter: char) -> Shortcut {
            Shortcut {
                ctrl: false,
                alt: false,
                shift: true,
                win: true,
                key: Key::Letter(letter),
            }
        }
        match self {
            Which::Screenshot => Some(win_shift('S')),
            Which::Record => Some(win_shift('R')),
            Which::TextExtractor => Some(win_shift('T')),
            Which::ColorPicker => Some(win_shift('C')),
            Which::PinClipboard | Which::ExtraScreenshot | Which::ExtraRecord => None,
        }
    }

    /// Tooltip and accessible label for the Reset button.
    const fn reset_tip(self) -> &'static str {
        match self {
            Which::Screenshot => "Reset to Win + Shift + S",
            Which::Record => "Reset to Win + Shift + R",
            Which::TextExtractor => "Reset to Win + Shift + T",
            Which::ColorPicker => "Reset to Win + Shift + C",
            Which::PinClipboard | Which::ExtraScreenshot | Which::ExtraRecord => "Reset to None",
        }
    }

    /// Static prefix for the drop-in animation id when this shortcut changes.
    const fn caps_in_id(self) -> &'static str {
        match self {
            Which::Screenshot => "caps-in-shortcuts.screenshot",
            Which::Record => "caps-in-shortcuts.record",
            Which::TextExtractor => "caps-in-shortcuts.text_extractor",
            Which::ColorPicker => "caps-in-shortcuts.color_picker",
            Which::PinClipboard => "caps-in-shortcuts.pin_clipboard",
            Which::ExtraScreenshot => "caps-in-shortcuts.extra_screenshot",
            Which::ExtraRecord => "caps-in-shortcuts.extra_record",
        }
    }

    fn from_name(name: &str) -> Option<Which> {
        Which::ALL.into_iter().find(|w| w.name() == name)
    }

    /// An extra key, and Pin from clipboard's, may be none; a main key always holds one.
    fn optional(self) -> bool {
        matches!(
            self,
            Which::PinClipboard | Which::ExtraScreenshot | Which::ExtraRecord
        )
    }

    pub(crate) fn get(self, s: &Settings) -> Option<Shortcut> {
        let k = &s.shortcuts;
        match self {
            Which::Screenshot => Some(k.screenshot),
            Which::Record => Some(k.record),
            Which::TextExtractor => Some(k.text_extractor),
            Which::ColorPicker => Some(k.color_picker),
            Which::PinClipboard => k.pin_clipboard,
            Which::ExtraScreenshot => k.extra_screenshot,
            Which::ExtraRecord => k.extra_record,
        }
    }

    /// Sets the key; `None` leaves a main key as it is. Pin from clipboard's switch follows
    /// its key: a key set turns it on (it has no other use), none turns it off.
    fn set(self, s: &mut Settings, value: Option<Shortcut>) {
        let k = &mut s.shortcuts;
        match (self, value) {
            (Which::PinClipboard, v) => {
                k.pin_clipboard = v;
                k.take_pin_clipboard_key = v.is_some();
            }
            (Which::Screenshot, Some(v)) => k.screenshot = v,
            (Which::Record, Some(v)) => k.record = v,
            (Which::TextExtractor, Some(v)) => k.text_extractor = v,
            (Which::ColorPicker, Some(v)) => k.color_picker = v,
            (Which::ExtraScreenshot, v) => k.extra_screenshot = v,
            (Which::ExtraRecord, v) => k.extra_record = v,
            (
                Which::Screenshot | Which::Record | Which::TextExtractor | Which::ColorPicker,
                None,
            ) => {}
        }
    }

    /// The take-over switch: its key, its getter and its setter.
    pub(crate) fn switch(self) -> Option<TakeSwitch> {
        match self {
            Which::Screenshot => Some((
                "shortcuts.take_screenshot_key",
                |s| s.shortcuts.take_screenshot_key,
                |s, v| s.shortcuts.take_screenshot_key = v,
            )),
            Which::Record => Some((
                "shortcuts.take_record_key",
                |s| s.shortcuts.take_record_key,
                |s, v| s.shortcuts.take_record_key = v,
            )),
            Which::TextExtractor => Some((
                "shortcuts.take_text_key",
                |s| s.shortcuts.take_text_key,
                |s, v| s.shortcuts.take_text_key = v,
            )),
            Which::ColorPicker => Some((
                "shortcuts.take_picker_key",
                |s| s.shortcuts.take_picker_key,
                |s, v| s.shortcuts.take_picker_key = v,
            )),
            Which::PinClipboard => Some((
                "shortcuts.take_pin_clipboard_key",
                |s| s.shortcuts.take_pin_clipboard_key,
                |s, v| s.shortcuts.take_pin_clipboard_key = v,
            )),
            Which::ExtraScreenshot | Which::ExtraRecord => None,
        }
    }

    pub(crate) fn description(self, s: &Settings) -> &'static str {
        match self {
            Which::Screenshot => "Opens the screenshot overlay. Off leaves it to Windows",
            Which::Record if s.screenshots.unified_overlay => {
                "Records as soon as you select an area. Off leaves it to Windows"
            }
            Which::Record => "Starts a screen recording. Off leaves it to Windows",
            Which::TextExtractor if !s.text.enabled => {
                "Left to Windows while text recognition is off"
            }
            Which::TextExtractor => "Copies the text in an area. Off leaves it to Windows",
            // Windows has no Win+Shift+C: other programs may (PowerToys' Color Picker).
            Which::ColorPicker => {
                "Picks a colour from the screen. Off leaves the key to other programs"
            }
            // No key until one is set: Snipaste's F3 is Find next in most programs.
            Which::PinClipboard => {
                "Pins the picture on the clipboard. Off leaves the key to other programs"
            }
            Which::ExtraScreenshot => "Optional second shortcut for screenshots",
            Which::ExtraRecord => "Optional second shortcut for screen recordings",
        }
    }
}

/// A settings write can outlive its window. Do not let it keep the
/// keyboard listener alive when no activation message came on close.
pub(super) fn stop_on_close(
    model: &Entity<Model>,
    window: &Window,
    cx: &App,
) -> gpui::Subscription {
    let owner = window.window_handle().window_id();
    let model = model.downgrade();
    cx.on_window_closed(move |cx, id| {
        if id == owner {
            let _ = model.update(cx, |m, cx| m.stop_recording(cx));
        }
    })
}

/// A shortcut being recorded.
pub(crate) struct Recording {
    which: Which,
    /// Tells the keys of this recording from those of an earlier one still on their way.
    id: u64,
    recorder: Recorder,
    listening: Option<Box<dyn Listening>>,
}

impl Model {
    /// A click on a shortcut: starts recording it, or stops if it was recording.
    fn toggle_recording(&mut self, which: Which, cx: &mut Context<Self>) {
        let same = self.recording.as_ref().is_some_and(|r| r.which == which);
        self.stop_recording(cx);
        if !same {
            self.start_recording(which, cx);
        }
    }

    fn start_recording(&mut self, which: Which, cx: &mut Context<Self>) {
        let (keys, events) = unbounded();
        let listening = match (self.key_source)(keys) {
            Ok(l) => l,
            Err(e) => {
                warn!("settings: cannot listen to the keyboard: {e}");
                self.problem = Some((
                    Problem {
                        title: "Couldn\u{2019}t listen to the keyboard",
                        message: "Select the shortcut again to try once more.",
                    },
                    false,
                ));
                cx.notify();
                return;
            }
        };
        // Never the id of an earlier recording, whose keys may still be on their way.
        self.recordings = self.recordings.wrapping_add(1);
        let id = self.recordings;
        // Ends when the channel does: the hook's thread drops its sender when it ends.
        cx.spawn(async move |model, cx| {
            while let Ok(event) = events.recv().await {
                if model.update(cx, |m, cx| m.on_key(id, event, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        self.recording = Some(Recording {
            which,
            id,
            recorder: Recorder::new(which.get(self.settings())),
            listening: Some(listening),
        });
        cx.notify();
    }

    /// Stops listening, if it was; the value stays as it is.
    pub(super) fn stop_recording(&mut self, cx: &mut Context<Self>) {
        if let Some(mut r) = self.recording.take() {
            if let Some(listening) = r.listening.take() {
                listening.end();
            }
            cx.notify();
        }
    }

    fn on_key(&mut self, id: u64, event: RecorderEvent, cx: &mut Context<Self>) {
        let Some(r) = self.recording.as_mut().filter(|r| r.id == id) else {
            return;
        };
        let which = r.which;
        match r.recorder.on_event(event).clone() {
            RecorderState::Done(shortcut) => {
                self.stop_recording(cx);
                self.apply_shortcut(which, Some(shortcut), cx);
            }
            // Esc: cancelled, nothing written (the file may hold a newer value by now).
            RecorderState::Idle(_) if event.cancels() => self.stop_recording(cx),
            // Backspace: none (a main key keeps its own).
            RecorderState::Idle(value) => {
                self.stop_recording(cx);
                self.apply_shortcut(which, value, cx);
            }
            RecorderState::Listening { .. } | RecorderState::Rejected(_) => cx.notify(),
        }
    }

    /// Writes `value` as the shortcut `which`, the one path for a recorded key and a reset;
    /// new caps drop into place. No key in a main key's place does nothing.
    pub(super) fn apply_shortcut(
        &mut self,
        which: Which,
        value: Option<Shortcut>,
        cx: &mut Context<Self>,
    ) {
        if value.is_none() && !which.optional() {
            return;
        }
        if which.get(self.settings()) != value {
            self.keys_changes = self.keys_changes.wrapping_add(1);
            self.keys_changed = vec![which];
        }
        // Written even when it looks the same: the file may hold another value by now.
        self.set(move |s| which.set(s, value), cx);
    }

    /// Reset: `which` back to its default.
    fn reset_shortcut(&mut self, which: Which, cx: &mut Context<Self>) {
        self.apply_shortcut(which, which.get(&Settings::default()), cx);
    }

    /// Reset all shortcuts: every key shown back to its default, in one write.
    fn reset_all_shortcuts(&mut self, cx: &mut Context<Self>) {
        let defaults = Settings::default();
        let changed: Vec<Which> = Which::shown(self.settings())
            .filter(|w| w.get(self.settings()) != w.get(&defaults))
            .collect();
        if changed.is_empty() {
            return;
        }
        self.stop_recording(cx);
        self.keys_changes = self.keys_changes.wrapping_add(1);
        self.keys_changed.clone_from(&changed);
        self.set(
            move |s| {
                for w in &changed {
                    w.set(s, w.get(&defaults));
                }
            },
            cx,
        );
    }

    /// The recorder's state while it records `which`.
    fn recording_state(&self, which: Which) -> Option<&RecorderState> {
        self.recording
            .as_ref()
            .filter(|r| r.which == which)
            .map(|r| r.recorder.state())
    }
}

/// The line for a shortcut Core could not register.
pub fn failed_line(shortcut: &str) -> String {
    format!(
        "{} couldn\u{2019}t be set up: another program may be using it",
        spaced(shortcut)
    )
}

/// Test lookup of the line [`failed_line`] makes for `shortcut`.
pub fn failed_selector(shortcut: &str) -> String {
    format!("shortcuts-failed-{shortcut}")
}

/// Where "Always use this tool for Win+Shift+S" stands, in words.
pub fn always_line(always: &Always) -> String {
    match always {
        Always::On => "On".to_owned(),
        Always::Off => "Off".to_owned(),
        Always::NeedsUserStep { step } => format!("Needs one step: {step}"),
        // Why stays in Core's log.
        Always::Failed { .. } => {
            "Windows didn\u{2019}t take the change. Turn the switch off and on to try again"
                .to_owned()
        }
    }
}

/// The "always" switch's line while it is on and first run isn't done: Core applies it with
/// the rest of the setup.
pub const ALWAYS_AFTER_SETUP: &str = "Applies when you finish setup";
/// The screenshot key's line while first run isn't done.
pub const KEY_AFTER_SETUP: &str = "Works once you finish setup";

/// Test lookup of the "always" switch's state: `on`, `needs-step`, `off`, `failed`,
/// `after-setup` while first run isn't done, or `unknown` while Core hasn't said.
pub fn always_selector(state: &str) -> String {
    format!("shortcuts-always-{state}")
}

fn always_state(always: Option<&Always>) -> &'static str {
    match always {
        Some(Always::On) => "on",
        Some(Always::Off) => "off",
        Some(Always::NeedsUserStep { .. }) => "needs-step",
        Some(Always::Failed { .. }) => "failed",
        None => "unknown",
    }
}

/// `Win+Shift+S` as Windows and Snipping Tool write it: `Win + Shift + S`.
pub(crate) fn spaced(text: &str) -> String {
    text.replace('+', " + ")
}

/// The keys a shortcut's caps show; none for no shortcut.
fn caps_of(value: Option<Shortcut>) -> Vec<SharedString> {
    value.map(keys_of_shortcut).unwrap_or_default()
}

/// The modifier keys held so far while listening (the recorder's `Win+Shift+`).
fn held_of(state: &RecorderState) -> Vec<SharedString> {
    match state {
        RecorderState::Listening { preview } => keys_of(preview),
        _ => Vec::new(),
    }
}

/// Conflicts between Alt+PrtScn (while `[shortcuts] take_window_key` is on) and any other
/// live shortcut shown on the Shortcuts page.
fn window_key_conflicts(s: &Settings) -> Vec<(String, String)> {
    if !s.shortcuts.take_window_key {
        return Vec::new();
    }
    let mut out = Vec::new();
    for w in Which::shown(s) {
        let live = match w {
            Which::Screenshot => s.shortcuts.take_screenshot_key,
            Which::Record => s.shortcuts.take_record_key,
            Which::TextExtractor => s.shortcuts.take_text_key && s.text.enabled,
            Which::ColorPicker => s.shortcuts.take_picker_key,
            Which::PinClipboard => s.shortcuts.take_pin_clipboard_key,
            Which::ExtraScreenshot | Which::ExtraRecord => true,
        };
        if live && w.get(s) == Some(ALT_PRINT_SCREEN) {
            out.push((
                format!("shortcuts-conflict-Alt+PrtScn-{}", w.name()),
                format!("Alt + PrtScn and {} are the same keys", w.title()),
            ));
        }
    }
    out
}

/// The lines about keys that don't work: those Core could not register, and those two
/// live settings share.
fn problem_lines(m: &Model) -> Vec<(String, String)> {
    let mut lines: Vec<(String, String)> = m
        .failed
        .iter()
        .map(|f| (failed_selector(f), failed_line(f)))
        .collect();
    for (a, b) in conflicts(m.settings()) {
        let title = |n: &str| Which::from_name(n).map_or(n.to_owned(), |w| w.title().to_owned());
        lines.push((
            format!("shortcuts-conflict-{a}-{b}"),
            format!("{} and {} are the same keys", title(&a), title(&b)),
        ));
    }
    lines.extend(window_key_conflicts(m.settings()));
    lines
}

/// The screenshot key's line and whether Core has not answered yet (`true` while checking).
fn key_status(m: &Model) -> (bool, &'static str) {
    let s = m.settings();
    let shortcut = s.shortcuts.screenshot;
    if m.core_down {
        return (false, NOT_RUNNING_TITLE);
    }
    if !s.shortcuts.take_screenshot_key {
        // Windows then opens the key's link, which "Always use this tool" sends to Facet.
        let line = if s.shortcuts.always_win_shift_s {
            "Still opens Facet via Always use this tool"
        } else {
            "Left to Windows (switch below is off)"
        };
        return (false, line);
    }
    if m.setup_done == Some(false) {
        return (false, KEY_AFTER_SETUP);
    }
    if !m.failed.is_empty() {
        let key = shortcut.to_string();
        if m.failed.contains(&key) {
            return (false, "Unavailable: another app may be using it");
        }
    }
    // The screenshot key always goes through the hook: one that is down (its watchdog puts
    // it back) is not "Active".
    if m.paused == Some(false) && m.hook_alive == Some(false) {
        return (false, "Reconnecting keyboard shortcuts\u{2026}");
    }
    match m.paused {
        None => (true, "Checking\u{2026}"),
        Some(true) => (false, "Paused"),
        Some(false)
            if Some(shortcut) == Which::Screenshot.default_shortcut()
                && s.shortcuts.always_win_shift_s
                && matches!(m.always, Some(Always::On)) =>
        {
            (false, "Active everywhere, including administrator windows")
        }
        Some(false) if Some(shortcut) == Which::Screenshot.default_shortcut() => {
            (false, "Active, except over administrator windows")
        }
        Some(false) => (false, "Active where Windows allows this shortcut"),
    }
}

/// Where the screenshot key stands, for its summary card (the same order as [`key_status`]):
/// Attention while Core is down, the key failed or the hook is reconnecting; Off while the
/// switch leaves it to Windows or setup is unfinished; Paused; `None` while Core has not
/// answered yet (the card keeps what it showed).
pub(super) fn key_hero(
    core_down: bool,
    take_on: bool,
    setup_done: Option<bool>,
    key_failed: bool,
    paused: Option<bool>,
    hook_alive: Option<bool>,
) -> Option<HeroState> {
    if core_down {
        return Some(HeroState::Attention);
    }
    if !take_on || setup_done == Some(false) {
        return Some(HeroState::Off);
    }
    if key_failed || (paused == Some(false) && hook_alive == Some(false)) {
        return Some(HeroState::Attention);
    }
    match paused {
        None => None,
        Some(true) => Some(HeroState::Paused),
        Some(false) => Some(HeroState::Active),
    }
}

/// The summary card: "Screenshot shortcut", where it stands, its clickable big keycaps
/// (rebind inline, cancel, reset to default), and the switch that takes it over from Windows.
fn summary(model: &Entity<Model>, m: &Model, cx: &App) -> AnyElement {
    let s = m.settings();
    let which = Which::Screenshot;
    let rec_state = m.recording_state(which);
    let recording = rec_state.is_some();
    let (asking, line) = key_status(m);
    let status_text: SharedString = match rec_state {
        Some(RecorderState::Rejected(why)) => (*why).into(),
        Some(_) => "Press a shortcut (Esc cancels)".into(),
        None => line.into(),
    };
    let status: AnyElement = match rec_state {
        Some(RecorderState::Rejected(why)) => div()
            .debug_selector(|| setting_selector("shortcuts.status"))
            .child(*why)
            .into_any_element(),
        Some(_) => div()
            .debug_selector(|| setting_selector("shortcuts.status"))
            .child("Press a shortcut (Esc cancels)")
            .into_any_element(),
        None => {
            let row = div()
                .truncate()
                .debug_selector(|| setting_selector("shortcuts.status"))
                .child(line);
            if asking {
                row.into_any_element()
            } else {
                row.with_animation(
                    ElementId::from((ElementId::from("key-status"), line)),
                    Animation::new(FADE_IN).with_easing(crate::widgets::motion::decelerate_at),
                    |this, t| this.opacity(t),
                )
                .into_any_element()
            }
        }
    };
    let value = which.get(s);
    let default = which.default_shortcut();
    let off = !s.shortcuts.take_screenshot_key || m.paused == Some(true);
    let inner: AnyElement = match rec_state {
        Some(st) => ListeningField::new(held_of(st)).into_any_element(),
        None => {
            let caps = div()
                .debug_selector(move || setting_selector(&format!("{}.caps", which.key())))
                .child(
                    Keycaps::new(caps_of(value))
                        .id("shortcuts.summary.caps")
                        .big()
                        .dim(off),
                );
            if m.keys_changed.contains(&which) {
                div()
                    .relative()
                    .child(caps)
                    .with_animation(
                        ("summary-caps-in", m.keys_changes as usize),
                        Animation::new(KEYS_IN),
                        |this, t| {
                            let (opacity, left) = drop_in(t, KEYS_IN);
                            this.top(px(-SLIDE * left)).opacity(opacity)
                        },
                    )
                    .into_any_element()
            } else {
                caps.into_any_element()
            }
        }
    };
    let stop = model.clone();
    let cancel = PushButton::new(ElementId::from((ElementId::from(which.key()), "cancel")))
        .kind(ButtonKind::Subtle)
        .icon(glyph::CANCEL)
        .accessible_label("Cancel")
        .when(recording, |b| {
            b.setting_selector_suffix(which.key(), ".cancel")
        })
        .on_click(move |_, _, cx| stop.update(cx, |m, cx| m.stop_recording(cx)));
    let differs = !recording && value != default;
    let tip = which.reset_tip();
    let reset_model = model.clone();
    let reset = div()
        .id(ElementId::from((ElementId::from(which.key()), "reset-tip")))
        .tooltip(crate::widgets::tooltip::tip(tip))
        .tooltip_show_delay(crate::widgets::tooltip::tip_delay_in(cx))
        .child(
            PushButton::new(ElementId::from((ElementId::from(which.key()), "reset")))
                .kind(ButtonKind::Subtle)
                .icon(glyph::UNDO)
                .accessible_label(tip)
                .when(differs, |b| {
                    b.setting_selector_suffix(which.key(), ".reset")
                })
                .on_click(move |_, _, cx| {
                    reset_model.update(cx, |m, cx| m.reset_shortcut(which, cx));
                }),
        );
    let take_model = model.clone();
    let take_on = s.shortcuts.take_screenshot_key;
    let hero = key_hero(
        m.core_down,
        s.shortcuts.take_screenshot_key,
        m.setup_done,
        m.failed.contains(&s.shortcuts.screenshot.to_string()),
        m.paused,
        m.hook_alive,
    );
    let keys_value = keys_spoken_value(value, rec_state);
    SummaryCard::new("shortcuts.summary", "Screenshot shortcut")
        .tile(glyph::KEYBOARD)
        .state(hero)
        .description(status)
        .line_text(status_text)
        .child(KeysButton {
            which,
            model: model.clone(),
            listening: recording,
            value_text: keys_value,
            inner,
        })
        .child(InlineReveal::new(
            ElementId::from((ElementId::from(which.key()), "cancel-slot")),
            recording,
            cancel,
        ))
        .child(InlineReveal::new(
            ElementId::from((ElementId::from(which.key()), "reset-slot")),
            differs,
            reset,
        ))
        .child(switch(
            "shortcuts.take_screenshot_key",
            which.title(),
            take_on,
            false,
            move |v, cx| {
                take_model.update(cx, |m, cx| {
                    m.set(move |s| s.shortcuts.take_screenshot_key = v, cx)
                });
            },
        ))
        .into_any_element()
}

/// The keys that don't work, in an InfoBar at the top of the page: it unfolds as a problem
/// comes and folds away, its lines kept, once the last one is fixed.
#[derive(IntoElement)]
struct Problems {
    lines: Vec<(String, String)>,
}

impl RenderOnce for Problems {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let showing = !self.lines.is_empty();
        let lines = kept(
            &ElementId::from("shortcut-problems"),
            showing.then_some(self.lines),
            window,
            cx,
        );
        let bar = lines.map(|lines| {
            let spoken: String = lines
                .iter()
                .map(|(_, text)| text.as_str())
                .collect::<Vec<_>>()
                .join(". ");
            // Found by tests only while they are there, not while they fold away.
            let line = |(selector, text): (String, String)| {
                div()
                    .when(showing, |this| this.debug_selector(move || selector))
                    .child(SharedString::from(text))
            };
            let mut lines = lines.into_iter();
            let first = lines.next().map(line).unwrap_or_else(div);
            lines
                .fold(InfoBar::new(Severity::Caution, first), |bar, l| {
                    bar.line(line(l))
                })
                .id("shortcut-problems-bar")
                .accessible_text(spoken)
                .inert(!showing)
                .into_any_element()
        });
        Fold::new("shortcut-problems", showing, bar)
            .max_height(160.0)
            .gap(CARD_GAP)
    }
}

/// The note under the colour picker's key while PowerToys' Color Picker, on, has the same
/// key and Facet takes it too; `None` otherwise.
fn powertoys_line(m: &Model) -> Option<String> {
    let k = &m.settings().shortcuts;
    m.powertoys_picker
        .filter(|pt| k.take_picker_key && pt.is(k.color_picker))
        .map(|_| {
            format!(
                "PowerToys Color Picker also uses {}. Only one of them opens. Change one of \
                 the two keys, or turn this switch off.",
                spaced(&k.color_picker.to_string())
            )
        })
}

/// Test lookup of the note [`powertoys_line`] makes.
pub const POWERTOYS_SELECTOR: &str = "shortcuts-powertoys-picker";

/// The PowerToys note under the colour picker's key, in an InfoBar that unfolds as it
/// comes and folds away, its line kept, when it goes.
#[derive(IntoElement)]
struct PowerToysNote {
    line: Option<String>,
}

impl RenderOnce for PowerToysNote {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let showing = self.line.is_some();
        let line = kept(
            &ElementId::from("shortcut-powertoys"),
            self.line,
            window,
            cx,
        );
        let bar = line.map(|line| {
            let spoken = SharedString::from(line.clone());
            let text = div()
                .when(showing, |this| {
                    this.debug_selector(|| POWERTOYS_SELECTOR.to_owned())
                })
                .child(SharedString::from(line));
            InfoBar::new(Severity::Caution, text)
                .id("shortcut-powertoys-bar")
                .accessible_text(spoken)
                .inert(!showing)
                .into_any_element()
        });
        Fold::new("shortcut-powertoys", showing, bar)
            .max_height(96.0)
            .gap(CARD_GAP)
    }
}

/// Current shortcut value or listening state announced on [`KeysButton`].
fn keys_spoken_value(value: Option<Shortcut>, state: Option<&RecorderState>) -> SharedString {
    match state {
        Some(RecorderState::Rejected(why)) => (*why).into(),
        Some(RecorderState::Listening { preview }) if !preview.is_empty() => {
            format!("Press a shortcut, {}", spaced(preview)).into()
        }
        Some(_) => "Press a shortcut".into(),
        None => match value {
            Some(s) => spaced(&s.to_string()).into(),
            None => "None".into(),
        },
    }
}

/// A shortcut's caps (or its listening field) as one button: a click starts recording, or
/// stops it.
#[derive(IntoElement)]
struct KeysButton {
    which: Which,
    model: Entity<Model>,
    /// The inner is the listening field.
    listening: bool,
    /// Announced current value or recording state.
    value_text: SharedString,
    /// The caps or the listening field.
    inner: AnyElement,
}

impl RenderOnce for KeysButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = palette(cx);
        let which = self.which;
        let id = ElementId::from((ElementId::from(which.key()), "keys"));
        let focus = keyed_focus(&id, window, cx);
        let ring = shows_focus(&focus, window);
        let model = self.model;
        // The caps and the listening field hand over with a fade: whichever came last
        // fades in where the other was.
        let v: f32 = transition(
            ElementId::from((id.clone(), "listen")),
            if self.listening { 1.0_f32 } else { 0.0 },
            glide(REVEAL),
            window,
            cx,
        );
        let shown = if self.listening { v } else { 1.0 - v }.clamp(0.0, 1.0);
        let hover = hover_state(&id, window, cx);
        let hovered = *hover.read(cx);
        let fill = faded(
            &id,
            "keys-fill",
            if hovered {
                p.subtle_hover
            } else {
                p.subtle_hover.opacity(0.0)
            },
            window,
            cx,
        );
        let inner = if shown < 1.0 {
            div().opacity(shown).child(self.inner).into_any_element()
        } else {
            self.inner
        };
        let delay = crate::widgets::tooltip::tip_delay_in(cx);
        let listening = self.listening;
        div()
            .id(id)
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .p(px(3.0))
            .rounded(px(RADIUS_CONTROL))
            .cursor_pointer()
            .role(Role::Button)
            .aria_label(which.change_label())
            .aria_value(self.value_text)
            .when(!listening, |this| {
                this.tooltip(crate::widgets::tooltip::tip(which.change_label()))
                    .tooltip_show_delay(delay)
            })
            .track_focus(&focus.tab_stop(true))
            .bg(fill)
            .on_hover(set_hover(hover))
            .active(|s| s.bg(p.subtle_pressed))
            .debug_selector(move || setting_selector(&format!("{}.keys", which.key())))
            .on_click(move |_, _, cx| {
                model.update(cx, |m, cx| m.toggle_recording(which, cx));
            })
            .child(inner)
            .when(ring, |this| this.child(focus_ring(RADIUS_CONTROL, &p)))
    }
}

/// A shortcut's card: its keys (click to record), Reset once they differ from the default,
/// and the switch that takes the key from Windows.
fn shortcut_card(model: &Entity<Model>, m: &Model, which: Which, cx: &App) -> AnyElement {
    let s = m.settings();
    let state = m.recording_state(which);
    let description: SharedString = match state {
        Some(RecorderState::Rejected(why)) => (*why).into(),
        Some(_) if which.optional() => "Press a shortcut (Esc cancels, Backspace clears)".into(),
        Some(_) => "Press a shortcut (Esc cancels)".into(),
        None => which.description(s).into(),
    };
    let value = which.get(s);
    let default = which.default_shortcut();
    let take = which.switch().map(|(key, get, set)| (key, get(s), set));
    let text_off = which == Which::TextExtractor && !s.text.enabled;
    // Pin from clipboard's switch means nothing until a key is set.
    let no_key = which == Which::PinClipboard && value.is_none();
    let left_to_windows = take.is_some_and(|(_, on, _)| !on) || text_off;

    let recording = state.is_some();
    let keys_value = keys_spoken_value(value, state);
    let keys_control: AnyElement = match state {
        Some(state) => KeysButton {
            which,
            model: model.clone(),
            listening: true,
            value_text: keys_value,
            inner: ListeningField::new(held_of(state)).into_any_element(),
        }
        .into_any_element(),
        // An unset optional shortcut shows a standard 32 px "Set shortcut" PushButton.
        None if value.is_none() => {
            let record_model = model.clone();
            PushButton::new(ElementId::from((ElementId::from(which.key()), "keys")))
                .icon(glyph::KEYBOARD)
                .label("Set shortcut")
                .accessible_label(which.change_label())
                .setting_selector_suffix(which.key(), ".keys")
                .on_click(move |_, _, cx| {
                    record_model.update(cx, |m, cx| m.toggle_recording(which, cx));
                })
                .into_any_element()
        }
        None => {
            let caps = div()
                .debug_selector(move || setting_selector(&format!("{}.caps", which.key())))
                .child(
                    Keycaps::new(caps_of(value))
                        .id(ElementId::from((ElementId::from(which.key()), "caps")))
                        .dim(left_to_windows),
                );
            let inner = if m.keys_changed.contains(&which) {
                // New keys drop into place.
                div()
                    .relative()
                    .child(caps)
                    .with_animation(
                        (which.caps_in_id(), m.keys_changes as usize),
                        Animation::new(KEYS_IN),
                        |this, t| {
                            let (opacity, left) = drop_in(t, KEYS_IN);
                            this.top(px(-SLIDE * left)).opacity(opacity)
                        },
                    )
                    .into_any_element()
            } else {
                caps.into_any_element()
            };
            KeysButton {
                which,
                model: model.clone(),
                listening: false,
                value_text: keys_value,
                inner,
            }
            .into_any_element()
        }
    };

    let stop = model.clone();
    // ✕ while it listens, Reset (↶) once the keys differ from the default: each unfolds
    // beside the keys as it comes and folds away as it goes.
    let cancel = PushButton::new(ElementId::from((ElementId::from(which.key()), "cancel")))
        .kind(ButtonKind::Subtle)
        .icon(glyph::CANCEL)
        .accessible_label("Cancel")
        .when(recording, |b| {
            b.setting_selector_suffix(which.key(), ".cancel")
        })
        .on_click(move |_, _, cx| stop.update(cx, |m, cx| m.stop_recording(cx)));
    let differs = !recording && value != default;
    let tip = which.reset_tip();
    let reset = model.clone();
    let reset = div()
        .id(ElementId::from((ElementId::from(which.key()), "reset-tip")))
        .tooltip(crate::widgets::tooltip::tip(tip))
        .tooltip_show_delay(crate::widgets::tooltip::tip_delay_in(cx))
        .child(
            PushButton::new(ElementId::from((ElementId::from(which.key()), "reset")))
                .kind(ButtonKind::Subtle)
                .icon(glyph::UNDO)
                .accessible_label(tip)
                // Found only while it is there, not while it folds away.
                .when(differs, |b| {
                    b.setting_selector_suffix(which.key(), ".reset")
                })
                .on_click(move |_, _, cx| {
                    reset.update(cx, |m, cx| m.reset_shortcut(which, cx));
                }),
        );
    let mut card = SettingsCard::new(
        ElementId::from((ElementId::from(which.key()), "card")),
        which.title(),
    )
    .icon(which.icon())
    .description(description)
    .wrap_narrow()
    .child(keys_control)
    .child(InlineReveal::new(
        ElementId::from((ElementId::from(which.key()), "cancel-slot")),
        recording,
        cancel,
    ))
    .child(InlineReveal::new(
        ElementId::from((ElementId::from(which.key()), "reset-slot")),
        differs,
        reset,
    ));
    if let Some((key, on, set)) = take {
        let model = model.clone();
        card = card.child(switch(
            key,
            which.title(),
            on,
            text_off || no_key,
            move |v, cx| {
                model.update(cx, |m, cx| m.set(move |s| set(s, v), cx));
            },
        ));
    }
    card.into_any_element()
}

/// "Always use this tool for Win+Shift+S", with where it stands and, when Windows needs
/// the user, a button to Default apps.
fn always_card(model: &Entity<Model>, m: &Model) -> AnyElement {
    let title = "Always use this tool for Win + Shift + S";
    let explain = "Over administrator windows, Win + Shift + S, R and T open the app you choose for MS-SCREENCLIP in Default apps";
    let on = m.settings().shortcuts.always_win_shift_s;
    // Until first run is done Core changes no Windows setting: the switch waits for the
    // setup, and no step in Windows is asked for meanwhile.
    let setup_due = m.setup_done == Some(false);
    // The switch says what was asked; the line adds what Windows does only where that
    // differs, or where Windows needs the user.
    let description: SharedString = match &m.always {
        _ if setup_due && on => format!("{explain}. {ALWAYS_AFTER_SETUP}").into(),
        _ if setup_due => explain.into(),
        Some(Always::On) if !on => format!("{explain}. Windows still has it on").into(),
        Some(Always::Off) if on => format!("{explain}. Not on in Windows yet").into(),
        Some(a @ (Always::NeedsUserStep { .. } | Always::Failed { .. })) => {
            format!("{explain}. {}", always_line(a)).into()
        }
        _ => explain.into(),
    };
    let state = if setup_due {
        "after-setup"
    } else {
        always_state(m.always.as_ref())
    };
    let needs_step = state == "needs-step";
    let set = model.clone();
    SettingsCard::new("shortcuts.always.card", title)
        .icon(glyph::SHIELD)
        .description(description)
        .wrap_description()
        .wrap_narrow()
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .debug_selector(move || always_selector(state))
                // Unfolds beside the switch while Windows needs the user, folds away after.
                .child(
                    InlineReveal::new(
                        "default-apps-slot",
                        needs_step,
                        PushButton::new("default-apps")
                            .label("Open Default apps")
                            .trailing(glyph::OPEN_OUT)
                            .when(needs_step, |b| b.setting_selector("shortcuts.default_apps"))
                            .on_click(|_, _, cx| {
                                open_off_thread(DEFAULT_APPS_PAGE, "Default apps", cx);
                            }),
                    )
                    .natural_width(200.0),
                )
                .child(switch(
                    "shortcuts.always_win_shift_s",
                    title,
                    on,
                    false,
                    move |v, cx| {
                        set.update(cx, |m, cx| {
                            m.set(move |s| s.shortcuts.always_win_shift_s = v, cx)
                        });
                    },
                )),
        )
        .into_any_element()
}

/// "Reset all shortcuts", a WinUI 3 `HyperlinkButton` at the page's foot; greyed while every
/// key is its default.
#[derive(IntoElement)]
struct ResetAll {
    model: Entity<Model>,
    enabled: bool,
}

impl RenderOnce for ResetAll {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let model = self.model;
        div().flex().pt(px(8.0)).pl(px(5.0)).child(
            PushButton::new("shortcuts.reset_all")
                .kind(ButtonKind::Hyperlink)
                .label("Reset all shortcuts")
                .disabled(!self.enabled)
                .setting_selector("shortcuts.reset_all")
                .on_click(move |_, _, cx| {
                    model.update(cx, |m, cx| m.reset_all_shortcuts(cx));
                }),
        )
    }
}

pub(super) fn page(model: &Entity<Model>, cx: &App) -> Vec<AnyElement> {
    let m = model.read(cx);
    let s = m.settings();
    let mut out = Vec::new();

    out.push(
        Problems {
            lines: problem_lines(m),
        }
        .into_any_element(),
    );
    out.push(summary(model, m, cx));

    out.push(section_header("Other shortcuts", false, cx));
    for which in Which::shown(s).filter(|w| *w != Which::Screenshot) {
        out.push(shortcut_card(model, m, which, cx));
        if which == Which::ColorPicker {
            out.push(
                PowerToysNote {
                    line: powertoys_line(m),
                }
                .into_any_element(),
            );
        }
    }

    out.push(section_header("Print screen key", false, cx));
    out.push(
        CardGroup::new()
            .row(
                switch_card(
                    model,
                    "shortcuts.take_print_screen",
                    PRINT_SCREEN_TITLE,
                    |s| s.shortcuts.take_print_screen,
                    |s, v| s.shortcuts.take_print_screen = v,
                    cx,
                )
                .icon(glyph::MONITOR)
                .description(PRINT_SCREEN_DESCRIPTION),
            )
            .row_if(
                switch_card_disabled(
                    model,
                    "shortcuts.print_screen_full_screen",
                    "PrtScn takes the whole screen at once",
                    |s| s.shortcuts.print_screen_full_screen,
                    |s, v| s.shortcuts.print_screen_full_screen = v,
                    !s.shortcuts.take_print_screen,
                    cx,
                )
                .dependent()
                .description("Off opens the overlay instead"),
                s.shortcuts.take_print_screen,
            )
            .into_any_element(),
    );
    out.push(
        switch_card(
            model,
            "shortcuts.take_window_key",
            WINDOW_KEY_TITLE,
            |s| s.shortcuts.take_window_key,
            |s, v| s.shortcuts.take_window_key = v,
            cx,
        )
        .icon(WINDOW_KEY_ICON)
        .description(WINDOW_KEY_DESCRIPTION)
        .into_any_element(),
    );

    out.push(section_header("Administrator windows", false, cx));
    out.push(always_card(model, m));

    let changed = Which::shown(s).any(|w| w.get(s) != w.default_shortcut());
    out.push(
        ResetAll {
            model: model.clone(),
            enabled: changed,
        }
        .into_any_element(),
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn closing_the_window_stops_recording_even_if_the_model_lives_on(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::client::{CoreClient, SettingsStore};
        use gpui::AppContext as _;
        use std::{cell::Cell, sync::Arc};

        struct Listener {
            stopped: Rc<Cell<bool>>,
            _keys: Sender<RecorderEvent>,
        }
        impl Listening for Listener {
            fn end(self: Box<Self>) {
                self.stopped.set(true);
            }
        }

        cx.update(|cx| cx.set_quit_mode(gpui::QuitMode::Explicit));
        let client = CoreClient::on_pipe("unused".into());
        let store = SettingsStore::open(None, Box::new(client.clone()));
        let model = cx.new(|_| Model::new(Arc::new(client), store));
        let stopped = Rc::new(Cell::new(false));
        let flag = Rc::clone(&stopped);
        let window = cx.add_empty_window();
        let _watch = window.update(|w, cx| stop_on_close(&model, w, cx));
        model.update(window, |m, cx| {
            m.key_source = Rc::new(move |keys| {
                Ok(Box::new(Listener {
                    stopped: Rc::clone(&flag),
                    _keys: keys,
                }))
            });
            m.start_recording(Which::Screenshot, cx);
            assert!(m.recording.is_some());
        });
        let other = window.add_empty_window();
        other.update(|w, _| w.remove_window());
        assert!(!stopped.get(), "another window closed");
        window.update(|w, _| w.remove_window());
        assert!(stopped.get());
        assert!(cx.read(|cx| model.read(cx).recording.is_none()));
    }

    #[test]
    fn the_shortcut_value_says_what_is_being_recorded() {
        let current = Some(ALT_PRINT_SCREEN);
        assert_eq!(keys_spoken_value(current, None).as_ref(), "Alt + PrtScn");
        assert_eq!(keys_spoken_value(None, None).as_ref(), "None");
        for (state, expected) in [
            (
                RecorderState::Listening {
                    preview: String::new(),
                },
                "Press a shortcut",
            ),
            (
                RecorderState::Listening {
                    preview: "Ctrl+F10".into(),
                },
                "Press a shortcut, Ctrl + F10",
            ),
            (RecorderState::Rejected("Already in use"), "Already in use"),
        ] {
            assert_eq!(keys_spoken_value(current, Some(&state)).as_ref(), expected);
        }
    }

    #[test]
    fn lines_name_the_shortcut_and_the_step() {
        assert!(failed_line("Ctrl+Alt+F10").contains("Ctrl + Alt + F10"));
        let step = Always::NeedsUserStep {
            step: snip_win::screenclip::CHOOSE_SNIP.to_owned(),
        };
        let line = always_line(&step);
        assert!(line.starts_with("Needs one step"));
        assert!(line.contains(snip_win::screenclip::CHOOSE_SNIP));
        assert_eq!(always_line(&Always::On), "On");
        assert_eq!(always_line(&Always::Off), "Off");
    }

    #[test]
    fn a_main_key_is_never_cleared() {
        let mut s = Settings::default();
        Which::Screenshot.set(&mut s, None);
        assert_eq!(s.shortcuts.screenshot.to_string(), "Win+Shift+S");
        s.shortcuts.extra_screenshot = Some(s.shortcuts.record);
        Which::ExtraScreenshot.set(&mut s, None);
        assert_eq!(s.shortcuts.extra_screenshot, None);
    }

    #[test]
    fn static_shortcut_metadata_matches_settings_defaults() {
        let defaults = Settings::default();
        for w in Which::ALL {
            let def = w.get(&defaults);
            assert_eq!(w.default_shortcut(), def, "{w:?}");
            let want_tip = match def {
                Some(s) => format!("Reset to {}", spaced(&s.to_string())),
                None => "Reset to None".to_owned(),
            };
            assert_eq!(w.reset_tip(), want_tip, "{w:?}");
            assert_eq!(w.change_label(), format!("Change the {}", w.title()));
        }
    }

    #[test]
    fn alt_prt_scn_switch_and_conflict_detection() {
        let mut s = Settings::default();
        assert!(s.shortcuts.take_window_key);
        assert_eq!(ALT_PRINT_SCREEN.to_string(), "Alt+PrtScn");
        assert!(WINDOW_KEY_TITLE.contains("Alt + PrtScn"));
        assert!(WINDOW_KEY_DESCRIPTION.contains("Off leaves it to Windows"));
        assert!(window_key_conflicts(&s).is_empty());

        s.shortcuts.extra_screenshot = Some(ALT_PRINT_SCREEN);
        assert_eq!(
            window_key_conflicts(&s),
            [(
                "shortcuts-conflict-Alt+PrtScn-extra_screenshot".to_owned(),
                "Alt + PrtScn and Extra screenshot shortcut are the same keys".to_owned(),
            )]
        );

        s.shortcuts.take_window_key = false;
        assert!(window_key_conflicts(&s).is_empty());

        s.shortcuts.take_window_key = true;
        s.shortcuts.extra_screenshot = None;
        s.shortcuts.text_extractor = ALT_PRINT_SCREEN;
        assert_eq!(window_key_conflicts(&s).len(), 1);
        s.text.enabled = false;
        assert!(window_key_conflicts(&s).is_empty());
    }
}
