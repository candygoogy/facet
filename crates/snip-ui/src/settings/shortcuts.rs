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

use futures::StreamExt as _;
use futures::channel::mpsc::{UnboundedSender, unbounded};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    Animation, AnimationExt as _, AnyElement, App, BoxShadow, Context, ElementId, Entity,
    FocusHandle, Hsla, InteractiveElement as _, IntoElement, ParentElement as _, RenderOnce, Role,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use snip_geometry::design::menu::SLIDE;
use snip_ipc::Always;
use snip_settings::{Settings, Shortcut};
use snip_win::screenclip::DEFAULT_APPS_PAGE;
use tracing::warn;

use super::{Model, open_off_thread, setting_selector, switch, switch_card};
use crate::home::NOT_RUNNING;
use crate::theme::{Palette, TypeRamp as _, palette};
use crate::widgets::card::{
    CARD_GAP, CardGroup, SettingsCard, SummaryCard, section_header, summary_tile,
};
use crate::widgets::controls::{ButtonKind, PushButton, focus_ring, shows_focus};
use crate::widgets::icon::glyph;
use crate::widgets::info_bar::{InfoBar, Severity};
use crate::widgets::keycaps::{Keycaps, ListeningField, keys_of};
use crate::widgets::motion::{
    Fold, InlineReveal, REVEAL, faded, glide, hover_state, kept, set_hover,
};
use crate::widgets::shortcut_recorder::{Recorder, RecorderEvent, RecorderState, conflicts};

/// How long a line that appears takes to fade in.
const FADE_IN: Duration = crate::widgets::motion::FAST;
/// The PrtScn take-over's title: `SettingTitle_PrintScreenBehavior`, with snip in Snipping
/// Tool's place.
pub(crate) const PRINT_SCREEN_TITLE: &str = "Use the Print screen key to open Facet";
/// Its description.
pub(crate) const PRINT_SCREEN_DESCRIPTION: &str = "Off leaves PrtScn to Windows";
/// How long new keys take to drop into place.
const KEYS_IN: Duration = crate::widgets::motion::FAST;

/// Starts listening to keys for the recorder, each sent on the channel; the result stops it
/// when ended or dropped. Swapped in tests, which must never take the user's keyboard.
pub type KeySource =
    Rc<dyn Fn(UnboundedSender<RecorderEvent>) -> Result<Box<dyn Listening>, String>>;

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
            let _ = keys.unbounded_send(event);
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
    ExtraScreenshot,
    ExtraRecord,
}

impl Which {
    /// Every shortcut setting, in the page's order.
    pub(crate) const ALL: [Which; 5] = [
        Which::Screenshot,
        Which::Record,
        Which::TextExtractor,
        Which::ExtraScreenshot,
        Which::ExtraRecord,
    ];

    /// The shortcuts the page shows: the recording ones only while recording is on.
    fn shown(s: &Settings) -> impl Iterator<Item = Which> + use<> {
        let recording = s.recording_offered();
        Which::ALL
            .into_iter()
            .filter(move |w| recording || !matches!(w, Which::Record | Which::ExtraRecord))
    }

    /// The card's glyph.
    fn icon(self) -> &'static str {
        match self {
            Which::Screenshot => glyph::CAMERA,
            Which::Record => glyph::VIDEO,
            Which::TextExtractor => glyph::FONT,
            Which::ExtraScreenshot | Which::ExtraRecord => glyph::ADD,
        }
    }

    /// The key's name in the settings file, as [`conflicts`] names it.
    fn name(self) -> &'static str {
        match self {
            Which::Screenshot => "screenshot",
            Which::Record => "record",
            Which::TextExtractor => "text_extractor",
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
            Which::ExtraScreenshot => "shortcuts.extra_screenshot",
            Which::ExtraRecord => "shortcuts.extra_record",
        }
    }

    pub(crate) fn title(self) -> &'static str {
        match self {
            Which::Screenshot => "Screenshot shortcut",
            Which::Record => "Recording shortcut",
            Which::TextExtractor => "Text extractor shortcut",
            Which::ExtraScreenshot => "Extra screenshot shortcut",
            Which::ExtraRecord => "Extra recording shortcut",
        }
    }

    fn from_name(name: &str) -> Option<Which> {
        Which::ALL.into_iter().find(|w| w.name() == name)
    }

    /// An extra key may be none; a main key always holds one.
    fn optional(self) -> bool {
        matches!(self, Which::ExtraScreenshot | Which::ExtraRecord)
    }

    pub(crate) fn get(self, s: &Settings) -> Option<Shortcut> {
        let k = &s.shortcuts;
        match self {
            Which::Screenshot => Some(k.screenshot),
            Which::Record => Some(k.record),
            Which::TextExtractor => Some(k.text_extractor),
            Which::ExtraScreenshot => k.extra_screenshot,
            Which::ExtraRecord => k.extra_record,
        }
    }

    /// Sets the key; `None` leaves a main key as it is.
    fn set(self, s: &mut Settings, value: Option<Shortcut>) {
        let k = &mut s.shortcuts;
        match (self, value) {
            (Which::Screenshot, Some(v)) => k.screenshot = v,
            (Which::Record, Some(v)) => k.record = v,
            (Which::TextExtractor, Some(v)) => k.text_extractor = v,
            (Which::ExtraScreenshot, v) => k.extra_screenshot = v,
            (Which::ExtraRecord, v) => k.extra_record = v,
            (Which::Screenshot | Which::Record | Which::TextExtractor, None) => {}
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
            Which::ExtraScreenshot | Which::ExtraRecord => None,
        }
    }

    pub(crate) fn description(self, s: &Settings) -> &'static str {
        match self {
            Which::Screenshot => "Opens the screenshot overlay. Off leaves it to Windows",
            Which::Record => "Starts a screen recording. Off leaves it to Windows",
            Which::TextExtractor if !s.text.enabled => {
                "Left to Windows while text recognition is off"
            }
            Which::TextExtractor => "Copies the text in an area. Off leaves it to Windows",
            Which::ExtraScreenshot => "A second key of your own for a screenshot",
            Which::ExtraRecord => "A second key of your own for a screen recording",
        }
    }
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
        let (keys, mut events) = unbounded();
        let listening = match (self.key_source)(keys) {
            Ok(l) => l,
            Err(e) => {
                warn!("settings: cannot listen to the keyboard: {e}");
                self.problem = Some(format!("Couldn\u{2019}t listen to the keyboard: {e}").into());
                cx.notify();
                return;
            }
        };
        // Never the id of an earlier recording, whose keys may still be on their way.
        self.recordings = self.recordings.wrapping_add(1);
        let id = self.recordings;
        // Ends when the channel does: the hook's thread drops its sender when it ends.
        cx.spawn(async move |model, cx| {
            while let Some(event) = events.next().await {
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
        Always::Failed { why } => format!("Couldn\u{2019}t change it: {why}"),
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
    value.map(|v| keys_of(&v.to_string())).unwrap_or_default()
}

/// The modifier keys held so far while listening (the recorder's `Win+Shift+`).
fn held_of(state: &RecorderState) -> Vec<SharedString> {
    match state {
        RecorderState::Listening { preview } => keys_of(preview),
        _ => Vec::new(),
    }
}

/// `value` as Windows writes a shortcut, or "None".
fn words_of(value: Option<Shortcut>) -> String {
    value.map_or_else(|| "None".to_owned(), |v| spaced(&v.to_string()))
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
    lines
}

/// Where the screenshot key stands, for the summary card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyState {
    /// snip has it.
    Active,
    /// It does nothing for snip now.
    Warn,
    /// snip hasn't answered yet.
    Asking,
}

/// The screenshot key's state and its line.
fn key_status(m: &Model) -> (KeyState, &'static str) {
    let s = m.settings();
    let key = s.shortcuts.screenshot.to_string();
    if m.core_down {
        return (KeyState::Warn, NOT_RUNNING);
    }
    if !s.shortcuts.take_screenshot_key {
        // Windows then opens the key's link, which "Always use this tool" sends to Facet.
        let line = if s.shortcuts.always_win_shift_s {
            "Off, but Windows still sends it to Facet: Always use this tool is on"
        } else {
            "Left to Windows while its switch below is off"
        };
        return (KeyState::Warn, line);
    }
    if m.setup_done == Some(false) {
        return (KeyState::Warn, KEY_AFTER_SETUP);
    }
    if m.failed.contains(&key) {
        return (
            KeyState::Warn,
            "Couldn\u{2019}t be set up: another program may be using it",
        );
    }
    // The screenshot key always goes through the hook: one that is down (its watchdog puts
    // it back) is not "Active".
    if m.paused == Some(false) && m.hook_alive == Some(false) {
        return (
            KeyState::Warn,
            "Not working right now: Facet is setting the keys up again",
        );
    }
    match m.paused {
        None => (KeyState::Asking, "Checking\u{2026}"),
        Some(true) => (
            KeyState::Warn,
            "Paused until you resume in General or Facet restarts",
        ),
        Some(false)
            if key == "Win+Shift+S"
                && s.shortcuts.always_win_shift_s
                && matches!(m.always, Some(Always::On)) =>
        {
            (
                KeyState::Active,
                "Active everywhere, also over administrator windows",
            )
        }
        Some(false) => (
            KeyState::Active,
            "Active, except over administrator windows",
        ),
    }
}

/// The summary card: "Your screenshot key", where it stands, and its keys as big caps.
fn summary(m: &Model, cx: &App) -> AnyElement {
    let p = palette(cx);
    let (state, line) = key_status(m);
    let dot = match state {
        KeyState::Active => Some((p.ok, p.ok_soft)),
        KeyState::Warn => Some((p.warn, p.warn.opacity(if p.dark { 0.10 } else { 0.18 }))),
        KeyState::Asking => None,
    };
    let status = div()
        .flex()
        .items_center()
        .gap(px(8.0))
        .debug_selector(|| setting_selector("shortcuts.status"))
        .when_some(dot, |this, (dot, ring)| {
            this.child(
                div()
                    .flex_none()
                    .size(px(7.0))
                    .rounded(px(3.5))
                    .bg(dot)
                    .shadow(vec![
                        BoxShadow::new(px(0.0), px(0.0), ring).spread_radius(px(3.0)),
                    ]),
            )
        })
        .child(div().truncate().child(line));
    // A state that arrives fades in; the first "Checking…" is simply there.
    let status = if state == KeyState::Asking {
        status.into_any_element()
    } else {
        status
            .with_animation(
                SharedString::from(format!("key-status-{line}")),
                Animation::new(FADE_IN).with_easing(crate::widgets::motion::decelerate_at),
                |this, t| this.opacity(t),
            )
            .into_any_element()
    };
    let s = m.settings();
    let off = !s.shortcuts.take_screenshot_key || m.paused == Some(true);
    let summary_glow = match state {
        KeyState::Active => p.ok,
        KeyState::Warn => p.warn,
        KeyState::Asking => p.accent,
    };
    SummaryCard::new("shortcuts.summary", "Your screenshot key")
        .lead(summary_tile(glyph::KEYBOARD, 0xa98bff, 0x5b3fd6))
        .lead_glow(summary_glow)
        .description(status)
        .child({
            let caps = Keycaps::new(caps_of(Some(s.shortcuts.screenshot)))
                .id("shortcuts.summary.caps")
                .big()
                .dim(off);
            if m.keys_changed.contains(&Which::Screenshot) {
                // A new screenshot key drops into place here too.
                div()
                    .relative()
                    .child(caps)
                    .with_animation(
                        SharedString::from(format!("summary-caps-in-{}", m.keys_changes)),
                        Animation::new(KEYS_IN).with_easing(crate::widgets::motion::decelerate_at),
                        |this, t| this.top(px(-SLIDE * (1.0 - t))).opacity(t),
                    )
                    .into_any_element()
            } else {
                caps.into_any_element()
            }
        })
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
                .into_any_element()
        });
        Fold::new("shortcut-problems", showing, bar)
            .max_height(160.0)
            .gap(CARD_GAP)
    }
}

/// A focus handle kept for the element `id` across frames.
fn keyed_focus(id: &ElementId, window: &mut Window, cx: &mut App) -> FocusHandle {
    window
        .use_keyed_state(ElementId::from((id.clone(), "focus")), cx, |_, cx| {
            cx.focus_handle()
        })
        .read(cx)
        .clone()
}

/// A shortcut's caps (or its listening field) as one button: a click starts recording, or
/// stops it.
#[derive(IntoElement)]
struct KeysButton {
    which: Which,
    model: Entity<Model>,
    /// The inner is the listening field.
    listening: bool,
    /// The caps or the listening field; none for the "Set shortcut" button.
    inner: Option<AnyElement>,
}

/// The "Set shortcut" button inside a [`KeysButton`]: a standard button whose fill is
/// `fill`.
fn set_shortcut(fill: Hsla, p: &Palette) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap(px(7.0))
        .h(px(30.0))
        .px(px(12.0))
        .rounded(px(crate::theme::RADIUS_CONTROL))
        .bg(fill)
        .border_1()
        .border_color(p.ctrl_stroke)
        .shadow(vec![
            BoxShadow::new(px(0.0), px(1.0), p.edge).inset(),
            BoxShadow::new(px(0.0), px(-1.0), p.ctrl_stroke_bottom).inset(),
        ])
        .type_body()
        .text_color(p.text)
        .child(glyph(glyph::KEYBOARD, 14.0))
        .child("Set shortcut")
        .into_any_element()
}

impl RenderOnce for KeysButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = palette(cx);
        let which = self.which;
        let id = ElementId::Name(format!("{}.keys", which.key()).into());
        let focus = keyed_focus(&id, window, cx);
        let ring = shows_focus(&focus, window);
        let selector = setting_selector(&format!("{}.keys", which.key()));
        let model = self.model;
        // The caps and the listening field hand over with a fade: whichever came last
        // fades in where the other was.
        let v: f32 = gpui_base::transition(
            ElementId::from((id.clone(), "listen")),
            if self.listening { 1.0_f32 } else { 0.0 },
            glide(REVEAL),
            window,
            cx,
        );
        let shown = if self.listening { v } else { 1.0 - v }.clamp(0.0, 1.0);
        let hover = hover_state(&id, window, cx);
        let fill = faded(
            &id,
            "keys-fill",
            if *hover.read(cx) {
                p.subtle_hover
            } else {
                p.subtle_hover.opacity(0.0)
            },
            window,
            cx,
        );
        // The "Set shortcut" button lights under the pointer as push buttons do (83 ms).
        let set_fill = faded(
            &id,
            "set-fill",
            if *hover.read(cx) {
                p.ctrl_hover
            } else {
                p.ctrl
            },
            window,
            cx,
        );
        let inner = self.inner.unwrap_or_else(|| set_shortcut(set_fill, &p));
        let inner = if shown < 1.0 {
            div().opacity(shown).child(inner).into_any_element()
        } else {
            inner
        };
        div()
            .id(id)
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .p(px(3.0))
            .rounded(px(8.0))
            .cursor_pointer()
            .role(Role::Button)
            .aria_label(SharedString::from(format!("Change the {}", which.title())))
            .track_focus(&focus.tab_stop(true))
            .bg(fill)
            .on_hover(set_hover(hover))
            .active(|s| s.bg(p.subtle_pressed))
            .debug_selector(move || selector)
            .on_click(move |_, _, cx| {
                model.update(cx, |m, cx| m.toggle_recording(which, cx));
            })
            .child(inner)
            .when(ring, |this| this.child(focus_ring(8.0, &p)))
    }
}

/// A shortcut's card: its keys (click to record), Reset once they differ from the default,
/// and the switch that takes the key from Windows.
fn shortcut_card(
    model: &Entity<Model>,
    m: &Model,
    which: Which,
    defaults: &Settings,
) -> AnyElement {
    let s = m.settings();
    let state = m.recording_state(which);
    let description: SharedString = match state {
        Some(RecorderState::Rejected(why)) => (*why).into(),
        Some(_) if which.optional() => {
            "Press the new shortcut. Esc cancels, Backspace removes it".into()
        }
        Some(_) => "Press the new shortcut. Esc cancels".into(),
        None => which.description(s).into(),
    };
    let value = which.get(s);
    let default = which.get(defaults);
    let take = which.switch().map(|(key, get, set)| (key, get(s), set));
    let left_to_windows =
        take.is_some_and(|(_, on, _)| !on) || (which == Which::TextExtractor && !s.text.enabled);

    let inner: Option<AnyElement> = match state {
        Some(state) => Some(ListeningField::new(held_of(state)).into_any_element()),
        // An unset optional shortcut, or the screenshot key, which the summary card above
        // already shows (S4: the keys once): a standard "Set shortcut" button.
        None if value.is_none() || which == Which::Screenshot => None,
        None => {
            let caps = div()
                .debug_selector(move || setting_selector(&format!("{}.caps", which.key())))
                .child(
                    Keycaps::new(caps_of(value))
                        .id(ElementId::Name(format!("{}.caps", which.key()).into()))
                        .dim(left_to_windows),
                );
            Some(if m.keys_changed.contains(&which) {
                // New keys drop into place.
                div()
                    .relative()
                    .child(caps)
                    .with_animation(
                        SharedString::from(format!("caps-in-{}-{}", which.key(), m.keys_changes)),
                        Animation::new(KEYS_IN).with_easing(crate::widgets::motion::decelerate_at),
                        |this, t| this.top(px(-SLIDE * (1.0 - t))).opacity(t),
                    )
                    .into_any_element()
            } else {
                caps.into_any_element()
            })
        }
    };

    let recording = state.is_some();
    let stop = model.clone();
    // ✕ while it listens, Reset (↶) once the keys differ from the default: each unfolds
    // beside the keys as it comes and folds away as it goes.
    let cancel = PushButton::new(SharedString::from(format!("{}.cancel", which.key())))
        .kind(ButtonKind::Subtle)
        .icon(glyph::CANCEL)
        .accessible_label("Cancel")
        .when(recording, |b| {
            b.test_selector(setting_selector(&format!("{}.cancel", which.key())))
        })
        .on_click(move |_, _, cx| stop.update(cx, |m, cx| m.stop_recording(cx)));
    let differs = !recording && value != default;
    let tip: SharedString = format!("Reset to {}", words_of(default)).into();
    let reset = model.clone();
    let reset = div()
        .id(SharedString::from(format!("{}.reset-tip", which.key())))
        .tooltip(crate::widgets::tooltip::tip(tip))
        .tooltip_show_delay(crate::widgets::tooltip::tip_delay())
        .child(
            PushButton::new(SharedString::from(format!("{}.reset", which.key())))
                .kind(ButtonKind::Subtle)
                .icon(glyph::UNDO)
                .accessible_label(format!("Reset to {}", words_of(default)))
                // Found only while it is there, not while it folds away.
                .when(differs, |b| {
                    b.test_selector(setting_selector(&format!("{}.reset", which.key())))
                })
                .on_click(move |_, _, cx| {
                    reset.update(cx, |m, cx| m.reset_shortcut(which, cx));
                }),
        );
    let mut card = SettingsCard::new(
        SharedString::from(format!("{}.card", which.key())),
        which.title(),
    )
    .icon(which.icon())
    .description(description)
    .child(KeysButton {
        which,
        model: model.clone(),
        listening: recording,
        inner,
    })
    .child(InlineReveal::new(
        SharedString::from(format!("{}.cancel-slot", which.key())),
        recording,
        cancel,
    ))
    .child(InlineReveal::new(
        SharedString::from(format!("{}.reset-slot", which.key())),
        differs,
        reset,
    ));
    if let Some((key, on, set)) = take {
        let model = model.clone();
        card = card.child(switch(key, which.title(), on, false, move |v, cx| {
            model.update(cx, |m, cx| m.set(move |s| set(s, v), cx));
        }));
    }
    card.into_any_element()
}

/// "Always use this tool for Win+Shift+S", with where it stands and, when Windows needs
/// the user, a button to Default apps.
fn always_card(model: &Entity<Model>, m: &Model) -> AnyElement {
    let title = "Always use this tool for Win+Shift+S";
    let explain = "Win+Shift+S opens Facet also over administrator windows";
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
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(10.0))
                .debug_selector(move || always_selector(state))
                // Unfolds beside the switch while Windows needs the user, folds away after.
                .child(
                    InlineReveal::new(
                        "default-apps-slot",
                        needs_step,
                        PushButton::new("default-apps")
                            .label("Open Default apps")
                            .trailing(glyph::OPEN_OUT)
                            .when(needs_step, |b| {
                                b.test_selector(setting_selector("shortcuts.default_apps"))
                            })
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

/// "Reset all shortcuts", a link at the page's foot; greyed while every key is its default.
#[derive(IntoElement)]
struct ResetAll {
    model: Entity<Model>,
    enabled: bool,
}

impl RenderOnce for ResetAll {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = palette(cx);
        let id = ElementId::Name("shortcuts.reset_all".into());
        let focus = keyed_focus(&id, window, cx);
        let ring = shows_focus(&focus, window);
        let enabled = self.enabled;
        let model = self.model;
        // The accent's text, greyed while there is nothing to reset, one into the other
        // through a short fade (83 ms); the pointer underlines it.
        let colour = faded(
            &id,
            "link-colour",
            if enabled {
                p.accent_text
            } else {
                p.text_disabled
            },
            window,
            cx,
        );
        div().flex().pt(px(10.0)).pl(px(4.0)).child(
            div()
                .id(id)
                .relative()
                .rounded(px(4.0))
                .type_body()
                .role(Role::Button)
                .aria_label("Reset all shortcuts")
                .debug_selector(|| setting_selector("shortcuts.reset_all"))
                .text_color(colour)
                .when(enabled, |this| {
                    this.cursor_pointer()
                        .track_focus(&focus.tab_stop(true))
                        .hover(|s| s.underline())
                        .on_click(move |_, _, cx| {
                            model.update(cx, |m, cx| m.reset_all_shortcuts(cx));
                        })
                })
                .child("Reset all shortcuts")
                .when(ring, |this| this.child(focus_ring(4.0, &p))),
        )
    }
}

pub(super) fn page(model: &Entity<Model>, cx: &App) -> Vec<AnyElement> {
    let m = model.read(cx);
    let s = m.settings();
    let defaults = Settings::default();
    let mut out = Vec::new();

    out.push(
        Problems {
            lines: problem_lines(m),
        }
        .into_any_element(),
    );
    out.push(summary(m, cx));

    out.push(section_header("Keys Facet takes over", false, cx));
    for which in Which::shown(s) {
        out.push(shortcut_card(model, m, which, &defaults));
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
                    false,
                    cx,
                )
                .icon(glyph::MONITOR)
                .description(PRINT_SCREEN_DESCRIPTION),
            )
            .row_if(
                switch_card(
                    model,
                    "shortcuts.print_screen_full_screen",
                    "PrtScn takes the whole screen at once",
                    |s| s.shortcuts.print_screen_full_screen,
                    |s, v| s.shortcuts.print_screen_full_screen = v,
                    !s.shortcuts.take_print_screen,
                    cx,
                )
                .dependent()
                .description("Off: PrtScn opens the overlay, as it does in Windows"),
                s.shortcuts.take_print_screen,
            )
            .into_any_element(),
    );

    out.push(section_header("Administrator windows", false, cx));
    out.push(always_card(model, m));

    let changed = Which::shown(s).any(|w| w.get(s) != w.get(&defaults));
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
}
