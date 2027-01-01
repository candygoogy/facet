//! The home window: a command bar
//! on the Mica (a 48-DIP band: the split New button, the only accent; then quiet
//! controls: the selection modes as a segmented control, the delay hugging its label,
//! and a "…" menu holding the switch that pauses snip's shortcuts and the way to the
//! settings), then a stage that shows what snip does: the overlay as it really looks over a
//! small desktop (its dashes march, the one animation on the page), the headline and the keys
//! that start one: the global keys ("anywhere"), then, past a divider, Ctrl+N ("in this
//! window"), which also works while the shortcuts are paused, so it never dims.
//! Labels are Snipping Tool's.
//!
//! New's chevron opens "New screenshot options" (Snipping Tool's "New snip options"): the actions,
//! New screenshot, New recording (while recording is on), Text extractor (while text
//! recognition is on) and Pin from clipboard (while Pin to screen is on; greyed unless the
//! clipboard holds a picture as the menu opens), each with its keys, as the tray menu lists
//! them. "…" holds the tray's Shortcuts switch and Quit; the gear opens Settings. While snip's shortcuts are paused an
//! InfoBar says so, with Resume. Each time the window becomes the active one it reads the
//! settings file again and asks Core's state, so keys or a pause changed in the settings
//! window meanwhile show here too.
//!
//! New (and each capture of its options; Pin from clipboard leaves the window open, the pin
//! showing over it) takes the window out of the picture first (cloaked,
//! one compositor pass later, or closed and [`HIDE_WAIT`] later when it can't be cloaked),
//! sends the request to Core, closes the window and ends the program unless another of its
//! windows is open (New closes the home window). The window starts
//! Core when it does not answer; if that fails it says so and stays.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Anchor, Animation, AnimationExt as _, AnyElement, App, AppContext as _, BoxShadow, ClickEvent,
    Context, DragMoveEvent, ElementId, Entity, ExternalPaths, FocusHandle, FontWeight,
    InteractiveElement as _, IntoElement, KeystrokeEvent, Modifiers, ParentElement as _, Render,
    Role, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task,
    WeakEntity, Window, canvas, div, px,
};
use snip_geometry::design::keycap;
use snip_geometry::design::menu;
use snip_ipc::{IpcError, Reply, Request};
use snip_settings::{MenuKeys, ModeName, Online, Settings};
use tracing::warn;

use crate::client::{CoreLink, SettingsStore, unknown_folder, write_change};
use crate::open_picture::{
    DROP_DASH_PERIOD, DROP_HEADLINE, DROP_LINE, DragKind, OPEN_ANOTHER, OPEN_PICTURE,
    OPEN_PICTURE_TIP, OpenProblem, StageWords, WRONG_DRAG_HEADLINE, WRONG_DRAG_LINE, classify_drag,
    display_file_name, drop_frame_rect, paint_drop_frame, supported_picture_extension,
};
use crate::theme::{RADIUS_CONTROL, TypeRamp as _, palette};
use crate::updates::{self, DOWNLOAD, Now, Updates};
use crate::widgets::a11y::A11yExt as _;
use crate::widgets::controls::{
    ACCENT_HOVER, ACCENT_PRESS, ButtonKind, PushButton, TextLink, accent_surface, accent_veil,
    focus_ring, shows_focus, swap_strengths,
};
use crate::widgets::dial::delay_fraction;
use crate::widgets::facet_menu::{FacetSelect, MenuEntry, MenuItem};
use crate::widgets::icon::glyph;
use crate::widgets::icon::glyph::{ADD, CHEVRON_DOWN, MORE};
use crate::widgets::info_bar::{InfoBar, Problem, Severity, settings_not_written};
use crate::widgets::keycaps::{Keycaps, keys_of};
use crate::widgets::menu_button::{MenuButton, MenuButtonKind};
use crate::widgets::motion::{
    BUSY_AFTER, FAST, HOVER_FADE, NORMAL, Transition, clear_pressed, decelerate, glide, hover_fade,
    set_hover, track_pressed, transition,
};
use crate::widgets::progress::ProgressLine;
use crate::widgets::scene::{SCENE_H, SelectionScene};
use crate::widgets::segmented::{Segment, Segmented};
use crate::widgets::title_bar::{NATIVE_CAPTION, TITLE_BAR_HEIGHT, TitleBar};
use crate::widgets::tooltip::{tip, tip_delay_in, tip_trail};

/// How long the window has been gone before the request is sent, so that it is not in the
/// picture: Windows animates a closing window. Only when the window can't be cloaked
/// ([`Hide`]); cloaked, it is off the screen one compositor pass later (about 4 ms).
pub const HIDE_WAIT: Duration = Duration::from_millis(200);

/// How New takes the window out of the picture before its request goes to Core.
pub trait Hide: Send + Sync {
    /// Cloaks `window` at once: still open, no longer drawn. False when it can't; the
    /// window is then closed and [`HIDE_WAIT`] waited out instead.
    fn cloak(&self, window: &Window) -> bool;

    /// Waits until the cloak is on the screen (one compositor pass); false when it can't
    /// tell, and [`HIDE_WAIT`] is waited out instead. Blocks: off the UI thread.
    fn settle(&self) -> bool;
}

/// DWM's cloak (`DWMWA_CLOAK`) and one composition pass (`DwmFlush`).
struct Dwm;

impl Hide for Dwm {
    fn cloak(&self, window: &Window) -> bool {
        crate::app::hwnd(window).is_some_and(snip_win::cloak_window)
    }

    fn settle(&self) -> bool {
        snip_win::wait_for_composition()
    }
}

/// How far the InfoBar slides as it comes and goes (a command menu's slide).
const BAR_SLIDE: f32 = menu::SLIDE;

/// The primary button: a new screenshot (`NewCaptureButtonTextBlock`).
pub const NEW: &str = "New";
/// The Settings card that pauses snip's shortcuts (snip's own; Snipping Tool has none).
pub const PAUSE: &str = "Pause shortcuts";
/// New's options: a new screenshot, as New.
pub const NEW_SCREENSHOT: &str = "New screenshot";
/// New's options: a new recording; offered while `recording.enabled` is on.
pub const NEW_RECORDING: &str = "New recording";
/// New's options: the Text extractor; offered while text recognition is on.
pub const TEXT_EXTRACTOR: &str = "Text extractor";
/// New's options: pins the clipboard's picture; offered while Pin to screen is on, and
/// enabled while the clipboard holds a picture.
pub const PIN_CLIPBOARD: &str = "Pin from clipboard";
/// "…": the switch that pauses snip's shortcuts or resumes them, as the tray's.
pub const SHORTCUTS: &str = "Shortcuts";
/// The gear that opens the settings window (`SettingsButton`): its tooltip and name.
pub const SETTINGS: &str = "Settings";
/// Shown when Core neither answers nor can be started: the InfoBar's title (Home) and the
/// summary card's (Settings > General).
pub const NOT_RUNNING_TITLE: &str = "Facet isn\u{2019}t running";
/// See [`NOT_RUNNING_TITLE`]: the InfoBar's message, what it means.
pub const NOT_RUNNING: &str = "Its keys won\u{2019}t work until it starts.";
/// See [`NOT_RUNNING_TITLE`]: the action, which starts Core again.
pub const TRY_AGAIN: &str = "Try again";
/// See [`TRY_AGAIN`]: what the button says while Core starts.
pub const STARTING: &str = "Starting\u{2026}";
/// The paused InfoBar's title, message and action.
pub const PAUSED_TITLE: &str = "Shortcuts are paused";
/// See [`PAUSED_TITLE`].
pub const PAUSED_MESSAGE: &str = "Facet\u{2019}s shortcuts are off until you resume them.";
/// "…": ends Core, as the tray menu's Quit Facet (the tray icon is off by default).
pub const QUIT: &str = "Quit Facet";
/// See [`PAUSED_TITLE`].
pub const RESUME: &str = "Resume";
/// The InfoBar while first run isn't done (Core takes no key until then): title, message
/// and action, which opens the Welcome page. Settings shows the same bar.
pub const SETUP_TITLE: &str = "Setup isn\u{2019}t finished";
/// See [`SETUP_TITLE`].
pub const SETUP_MESSAGE: &str = "Facet\u{2019}s keys do nothing until you finish setup.";
/// See [`SETUP_TITLE`].
pub const FINISH_SETUP: &str = "Finish setup";
/// The question shown until answered, while nothing else needs saying: title, message and
/// answers.
pub const ONLINE_TITLE: &str = "Let Facet look for new versions?";
/// See [`ONLINE_TITLE`].
pub const ONLINE_MESSAGE: &str = "Once a day. Update checks never send your captures.";
/// See [`ONLINE_TITLE`]: turns "Allow Facet to go online" on.
pub const ALLOW: &str = "Allow";
/// See [`ONLINE_TITLE`]: leaves it off, for good.
pub const NO_THANKS: &str = "No thanks";
/// A new version's bar: puts this version away; Settings still offers it.
pub const NOT_NOW: &str = "Not now";
/// How long the "no picture on the clipboard" InfoBar stays before leaving by itself.
pub const CLIPBOARD_BAR_HOLD: Duration = Duration::from_secs(5);
/// Timeout (ms) for opening and decoding a large picture file in Core.
const OPEN_TIMEOUT_MS: u32 = 30_000;
/// Step interval for the drop frame's marching accent dashes (10-px period = 640 ms).
const DROP_MARCH_STEP: Duration = Duration::from_millis(64);
/// The stage's headline.
pub const HEADLINE: &str = "Capture anything on your screen";

/// The selection modes, in Snipping Tool's order, with their labels
/// (`snippingMode*DropDownOption`).
pub(crate) const MODES: [(ModeName, &str); 4] = [
    (ModeName::Rectangle, "Rectangle"),
    (ModeName::Window, "Window"),
    (ModeName::FullScreen, "Full screen"),
    (ModeName::Freeform, "Freeform"),
];

/// The delays in seconds, with their labels (`SnipDelayNoDelay`, `DelayedSnip*Seconds`).
const DELAYS: [(u8, &str); 4] = [
    (0, "No delay"),
    (3, "3-second delay"),
    (5, "5-second delay"),
    (10, "10-second delay"),
];

/// The modes' name for assistive technology (`snippingModeDropdown` tooltip, "Snipping
/// area": Facet says screenshot everywhere, as the capture bar's tooltip).
const MODE_NAME: &str = "Screenshot area";
/// The delay list's name for assistive technology (`SnipDelayButton` tooltip, "Delay snip").
const DELAY_NAME: &str = "Screenshot delay";
/// New's name for assistive technology (`NewCaptureButton/AutomationProperties/Name/Snip`).
const NEW_NAME: &str = "New screenshot";
/// New's tooltip, with its key (`NewCaptureButton/ToolTipService/ToolTip/Snip`).
const NEW_TIP: &str = "New screenshot (Ctrl + N)";
/// New's key in this window, as the stage shows it.
const NEW_KEY: &str = "Ctrl+N";
/// The stage's labels for where its keys work.
const KEYS_ANYWHERE: &str = "anywhere";
/// See [`KEYS_ANYWHERE`].
const KEYS_HERE: &str = "in this window";
/// The chevron's menu (`SnipDelayButtonFlyout/AutomationProperties/Name`, "New snip options").
const NEW_OPTIONS: &str = "New screenshot options";
/// The "…" menu's name.
const MORE_NAME: &str = "More options";

/// How long a message takes to fade in or out.
const FADE_IN: Duration = crate::widgets::motion::FAST;
/// Top border thickness of Home's full-bleed `LayerOnMicaBaseAlt` stage sheet.
const SHEET_BORDER_T: f32 = 1.0;
/// Balanced command bar height on the Mica Alt header band right below the title bar (6 px
/// top and bottom breathing room around 32 px controls so every control lands on integer DIPs).
pub const BAR_H: f32 = 44.0;
/// Home's default and minimum height in DIPs: 474 DIPs below the title bar (44-DIP Mica Alt
/// command bar + 1 px top border + 429-DIP stage) plus the integrated 32-DIP title bar when
/// [`NATIVE_CAPTION`] is enabled (`506` DIPs). Tall enough for the two-line InfoBar (`68` DIPs
/// at `12` DIPs) plus a `14`-DIP gap above the full `332`-DIP stage block.
pub const HOME_HEIGHT: f32 = 474.0
    + if NATIVE_CAPTION {
        TITLE_BAR_HEIGHT
    } else {
        0.0
    };
/// Total chrome height above the stage (integrated 32-DIP title bar + 44-DIP command bar +
/// 1 px stage-sheet top border = `77` DIPs).
const TOP_CHROME: f32 = if NATIVE_CAPTION {
    TITLE_BAR_HEIGHT + BAR_H + SHEET_BORDER_T
} else {
    BAR_H + SHEET_BORDER_T
};
/// The stage's height: [`HOME_HEIGHT`] less the title bar, command bar, and sheet top border
/// (`429` DIPs).
pub const STAGE_H: f32 = HOME_HEIGHT - TOP_CHROME;
/// The stage's block: the scene, 20, the headline (28), 12, the keys (26: the global keys and
/// Ctrl+N share one row, so the block still fits under an InfoBar), and the countdown line's
/// 26 always reserved, so nothing jumps when it shows.
pub const BLOCK_H: f32 = SCENE_H + 20.0 + 28.0 + 12.0 + 26.0 + 10.0 + 16.0;
/// Where the block starts while an InfoBar shows: 14 below a two-line WinUI InfoBar
/// (68 high at top 12 -> bottom 80 -> block top 94).
pub const BLOCK_TOP_UNDER_BAR: f32 = 12.0 + 68.0 + 14.0;
// The block fits under an InfoBar at the default height.
const _: () = assert!(BLOCK_TOP_UNDER_BAR + BLOCK_H <= STAGE_H);

/// Test lookups (`VisualTestContext::debug_bounds`); recorded only in test builds.
pub const NEW_SELECTOR: &str = "home-new";
/// See [`NEW_SELECTOR`]: New's chevron, which opens its options.
pub const NEW_OPTIONS_SELECTOR: &str = "home-new-options";
/// See [`NEW_SELECTOR`]: New's options' rows.
pub const NEW_SCREENSHOT_SELECTOR: &str = "home-new-screenshot";
/// See [`NEW_OPTIONS_SELECTOR`].
pub const NEW_RECORDING_SELECTOR: &str = "home-new-recording";
/// See [`NEW_OPTIONS_SELECTOR`].
pub const TEXT_EXTRACTOR_SELECTOR: &str = "home-text-extractor";
/// See [`NEW_OPTIONS_SELECTOR`].
pub const PIN_CLIPBOARD_SELECTOR: &str = "home-pin-clipboard";
/// See [`NEW_SELECTOR`]: the Shortcuts switch in "…".
pub const SHORTCUTS_SELECTOR: &str = "home-shortcuts";
/// See [`NEW_SELECTOR`]: the modes' segmented control.
pub const MODE_SELECTOR: &str = "home-mode";
/// See [`NEW_SELECTOR`].
pub const DELAY_SELECTOR: &str = "home-delay";
/// See [`NEW_SELECTOR`].
pub const PROBLEM_SELECTOR: &str = "home-problem";
/// See [`NEW_SELECTOR`]: the "not running" bar's Try again.
pub const TRY_AGAIN_SELECTOR: &str = "home-try-again";
/// See [`NEW_SELECTOR`]: the More menu button.
pub const MORE_SELECTOR: &str = "home-more";
/// The Open a picture button left of the Settings gear.
pub const OPEN_PICTURE_SELECTOR: &str = "home-open-picture";
/// New's options: the Open a picture row.
pub const OPEN_PICTURE_ROW_SELECTOR: &str = "home-open-picture-row";
/// The InfoBar shown when opening a picture failed.
pub const OPEN_PROBLEM_SELECTOR: &str = "home-open-problem";
/// The expanding accent drop frame while dragging a picture over Home.
pub const DROP_FRAME_SELECTOR: &str = "home-drop-frame";
/// The stage's headline (rest, drop, wrong kind, or slow "Opening …").
pub const HEADLINE_SELECTOR: &str = "home-headline";
/// The stage's subtitle / keys line under the headline.
pub const STAGE_LINE_SELECTOR: &str = "home-stage-line";
/// The Settings gear at the command bar's right end.
pub const SETTINGS_SELECTOR: &str = "home-settings";
/// See [`NEW_SELECTOR`]: the stage's scene.
pub const SCENE_SELECTOR: &str = "home-scene";
/// See [`NEW_SELECTOR`]: the paused InfoBar.
pub const PAUSED_SELECTOR: &str = "home-paused";
/// See [`NEW_SELECTOR`]: the paused InfoBar's Resume.
pub const RESUME_SELECTOR: &str = "home-resume";
/// See [`NEW_SELECTOR`]: the InfoBar while first run isn't done.
pub const SETUP_SELECTOR: &str = "home-setup";
/// See [`NEW_SELECTOR`]: that bar's "Finish setup".
pub const FINISH_SETUP_SELECTOR: &str = "home-finish-setup";
/// See [`NEW_SELECTOR`]: the question's bar.
pub const ONLINE_SELECTOR: &str = "home-online";
/// See [`NEW_SELECTOR`]: the bar that tells of a new version.
pub const UPDATE_SELECTOR: &str = "home-update";
/// See [`NEW_SELECTOR`]: the bar of an answer that could not be written.
pub const NOT_SAVED_SELECTOR: &str = "home-not-saved";
/// See [`NEW_SELECTOR`]: the first button of those three (Allow, Download, Cancel, Install,
/// Try again).
pub const BAR_FIRST_SELECTOR: &str = "home-bar-first";
/// See [`BAR_FIRST_SELECTOR`]: the second (No thanks, Not now).
pub const BAR_SECOND_SELECTOR: &str = "home-bar-second";
/// See [`NEW_SELECTOR`]: "See what's new".
pub const NEWS_SELECTOR: &str = "home-news";
/// See [`NEW_SELECTOR`]: the stage's Ctrl+N hint, "in this window".
pub const NEW_KEY_SELECTOR: &str = "home-keys-here";
/// See [`NEW_SELECTOR`]: the InfoBar as it slides, coming or going.
pub const INFO_BAR_SELECTOR: &str = "home-info-bar";
/// See [`NEW_SELECTOR`]: Home's unified `LayerOnMicaBaseAlt` sheet under the 32-DIP title bar.
pub const SHEET_SELECTOR: &str = "home-sheet";
/// See [`NEW_SELECTOR`]: Home's 44-DIP command bar inside the top of the unified sheet.
pub const COMMAND_BAR_SELECTOR: &str = "home-command-bar";

/// Test lookup of the stage's keycaps for `shortcut` (`Win+Shift+S`, `PrtScn`).
pub fn keys_selector(shortcut: &str) -> String {
    format!("home-keys-{shortcut}")
}

/// The segment of each mode, as tests find it.
pub fn mode_selector(mode: ModeName) -> &'static str {
    match mode {
        ModeName::Rectangle => "home-mode-rectangle",
        ModeName::Window => "home-mode-window",
        ModeName::FullScreen => "home-mode-full-screen",
        ModeName::Freeform => "home-mode-freeform",
    }
}

/// The modes' icons (one 1.3 stroke), and the delay's clock.
const ICON_RECT: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><rect x="2.2" y="3.2" width="11.6" height="9.6" rx="1.6" fill="none" stroke="#fff" stroke-width="1.3" stroke-dasharray="2.3 1.6"/></svg>"##;
const ICON_WINDOW: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><rect x="2.2" y="3.2" width="11.6" height="9.6" rx="1.6" fill="none" stroke="#fff" stroke-width="1.3"/><path d="M2.2 6h11.6" stroke="#fff" stroke-width="1.3"/></svg>"##;
const ICON_FULL: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><rect x="1.8" y="2.8" width="12.4" height="8.6" rx="1.4" fill="none" stroke="#fff" stroke-width="1.3"/><path d="M6 13.6h4" stroke="#fff" stroke-width="1.3" stroke-linecap="round"/></svg>"##;
const ICON_FREE: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M3.2 9.5c-.8-3 1.6-6.2 5-6.2 3.3 0 5.3 2.3 4.5 4.7-.7 2.2-3 2-4 3.6-.8 1.3-.6 2.4-2.1 2.4-1.6 0-2.8-1.7-3.4-4.5z" fill="none" stroke="#fff" stroke-width="1.3" stroke-dasharray="2.3 1.6"/></svg>"##;

pub(crate) fn mode_icon(mode: ModeName) -> &'static [u8] {
    match mode {
        ModeName::Rectangle => ICON_RECT,
        ModeName::Window => ICON_WINDOW,
        ModeName::FullScreen => ICON_FULL,
        ModeName::Freeform => ICON_FREE,
    }
}

/// What the Settings item does.
type OpenSettings = Rc<dyn Fn(&mut Window, &mut App)>;
/// Shows Windows' Open dialog over `owner` (0 for none); tests plug in a stand-in.
type PickFile = Arc<dyn Fn(isize) -> Option<PathBuf> + Send + Sync>;

/// An in-flight picture open waiting on Core.
#[derive(Debug, Clone)]
struct Opening {
    /// Short display name for "Opening <name>…" after 400 ms.
    name: SharedString,
    /// True once [`BUSY_AFTER`] (400 ms) has elapsed and Core has not answered yet.
    shown: bool,
}

/// The InfoBar over the stage.
#[derive(Debug, Clone, PartialEq)]
enum Bar {
    /// Core can't be reached, nor started.
    NotRunning,
    /// Opening a picture failed (damaged, wrong kind, too large, several files, or empty clipboard).
    OpenProblem(OpenProblem),
    /// First run isn't done: Core takes no key.
    Setup,
    /// The shortcuts are paused.
    Paused,
    /// An answer given here could not be written.
    NotSaved(Problem),
    /// May Facet go online? Shown until answered.
    Online,
    /// A new version, its download and its installation.
    Update(Now),
    /// A successful install, only on the Home opened by Setup.
    Updated,
}

impl Bar {
    /// Whether `other` takes this one's place without a fade: a download's bar counting on.
    fn stays_as(&self, other: &Bar) -> bool {
        match (self, other) {
            (Bar::Update(a), Bar::Update(b)) => a.same_kind(b),
            _ => self == other,
        }
    }

    /// How many buttons take the focus through [`Home::bar_focus`].
    fn buttons(&self) -> usize {
        match self {
            Bar::NotRunning | Bar::Setup | Bar::Paused => 1,
            Bar::OpenProblem(p) => usize::from(p.has_open_another()),
            Bar::NotSaved(_) | Bar::Updated => 1,
            Bar::Online => 2,
            Bar::Update(now) => match now {
                Now::Available { .. } | Now::Ready { .. } => 2,
                Now::Installing { .. } => 0,
                _ => 1,
            },
        }
    }
}

/// Home and Settings both tell the update helper what they wrote.
/// Keep replies in order too, so no late reply can undo Off, restore
/// a dismissed update or bring back a question already answered.
pub(crate) struct OnlineWrite(async_channel::Receiver<()>);

impl gpui::Global for OnlineWrite {}

impl OnlineWrite {
    pub(crate) fn pending(cx: &App) -> Option<async_channel::Receiver<()>> {
        let pending = &cx.try_global::<Self>()?.0;
        (!pending.is_closed()).then(|| pending.clone())
    }

    /// Join the queue before the worker starts. Keep the sender through
    /// the reply, then drop it to wake later writes and waiting windows.
    pub(crate) fn begin(cx: &mut App) -> impl Future<Output = async_channel::Sender<()>> + use<> {
        let earlier = Self::pending(cx);
        let (done, pending) = async_channel::bounded(1);
        cx.set_global(Self(pending));
        async move {
            if let Some(earlier) = earlier {
                let _ = earlier.recv().await;
            }
            done
        }
    }
}

/// What this window writes to the settings.
#[derive(Debug, Clone, PartialEq)]
enum Choice {
    /// Allow, or No thanks.
    Online(bool),
    /// Not now, for this version.
    NotNow(SharedString),
}

impl Choice {
    fn apply(&self, s: &mut Settings) {
        let general = &mut s.general;
        match self {
            // Home only answers an open question. Keep an explicit
            // choice made in the file while the answer was waiting.
            Choice::Online(_) if general.online != Online::Ask => {}
            Choice::Online(true) => general.online = Online::On,
            Choice::Online(false) => general.online = Online::Off,
            Choice::NotNow(version) => general.update_not_now = version.to_string(),
        }
    }
}

/// The home window's content.
pub struct Home {
    core: Arc<dyn CoreLink>,
    /// The settings file, read again whenever the window becomes the active one.
    store: SettingsStore,
    open_settings: OpenSettings,
    /// `recording.enabled`: New's options offer a recording.
    recording: bool,
    /// Text recognition is on: New's options offer the Text extractor.
    text: bool,
    /// Pin to screen is on: New's options offer Pin from clipboard.
    pins: bool,
    /// Whether the clipboard holds a picture, asked as New's options open.
    clipboard: Rc<dyn Fn() -> bool>,
    /// Clipboard sequence at the instant Ctrl+V is handled.
    clipboard_number: fn() -> u32,
    /// The keys New's options show beside each action.
    menu_keys: Rc<MenuKeys>,
    new_focus: FocusHandle,
    /// The buttons of the question's and the updates' bars: one bar's hand the focus to the
    /// next one's.
    bar_focus: [FocusHandle; 2],
    updates: Entity<Updates>,
    /// The bar the updates ask for.
    update: Option<Now>,
    installed: bool,
    /// The question waits to be asked, or shows: until it is answered.
    question: bool,
    waiting_for_answer: bool,
    /// Choices on their way to the settings file, one write at a time.
    choices: Vec<Choice>,
    saving: bool,
    /// The choice that could not be written, for Try again.
    not_saved: Option<(Problem, Choice)>,
    /// Kept across the turn so Back can return to the gear.
    settings_focus: FocusHandle,
    /// The window shows this view (Settings shares the window): Ctrl+N works only then.
    shown: bool,
    /// Chosen delay index into [`DELAYS`].
    delay_ix: usize,
    /// The mode remembered in the settings, shown until the user chooses one here.
    remembered: ModeName,
    /// The mode the user chose here; `None` lets Core use the remembered one.
    mode: Option<ModeName>,
    /// Core's shortcuts are paused, as Core last said; `None` until it answers.
    paused: Option<bool>,
    /// Pause state used to draw the Shortcuts switch, absent while More is closed.
    menu_pause: Cell<Option<Option<bool>>>,
    /// First run is done, as Core last said; `None` until it answers.
    setup_done: Option<bool>,
    /// Only the latest status read or shortcut change can update the bar.
    waiting: Option<HomeRequest>,
    /// The bar another one replaced, fading out under it.
    bar_leaving: Option<Bar>,
    /// The bar shown last, drawn while it slides away once no bar is due.
    bar_last: Option<Bar>,
    /// Counts the bars replacing one another, so each cross-fade starts afresh.
    bar_turns: u32,
    /// Core neither answers nor can be started: the stage says so, with Try again.
    down: bool,
    /// New or Record was pressed: the window is on its way out.
    leaving: bool,
    /// Leaving, begun from New's own part, has waited on Core longer than [`BUSY_AFTER`]:
    /// New says "Starting…" ([`Via::says_starting`]).
    busy: bool,
    /// The screenshot key as the settings hold it, when snip takes it ("Win+Shift+S").
    key: Option<SharedString>,
    /// snip takes the Print screen key.
    print_screen: bool,
    scene: Entity<SelectionScene>,
    /// How New takes the window out of the picture.
    hide: Arc<dyn Hide>,
    /// Opens Windows' file dialog (or a test stand-in).
    pick_file: PickFile,
    /// True while Windows' Open dialog is showing.
    dialog_open: bool,
    /// Active file drag hovering over Home.
    drag_over: Option<DragKind>,
    /// True only when a hidden-desktop picture maker locks `drag_over` without an OS drag.
    drag_preview: bool,
    /// Marching phase (0..10) of the accent drop frame while dragging a supported picture.
    drop_phase: u8,
    /// Timer advancing `drop_phase` while `drag_over == Some(DragKind::Good)`.
    drop_march: Option<Task<()>>,
    /// In-flight picture open waiting on Core.
    opening: Option<Opening>,
    /// Generation counter for in-flight opens and auto-dismissing bars.
    open_gen: u64,
    /// Failure bar from opening a picture (cleared on next open or after 5 s for clipboard).
    open_problem: Option<OpenProblem>,
    /// Auto-dismiss timer for clipboard hints.
    clipboard_bar_timer: Option<Task<()>>,
    /// Optional async gate awaited before asking Core to open a picture (tests).
    open_gate: Option<async_channel::Receiver<()>>,
    /// Whether `Home` renders its own integrated 48-DIP TitleBar (standalone mode);
    /// `MainWindow` sets this to `false` because `MainWindow` hosts the fixed TitleBar above
    /// the drill-in content box.
    own_title_bar: bool,
    _activation: Subscription,
    _ctrl_n: Subscription,
    _updates: Subscription,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HomeRequest {
    Status(u64),
    Pause(u64),
}

impl Home {
    /// The window's content with the settings in `store`. It asks Core's state at once,
    /// starting Core if it does not answer, and again (with the settings read again) each
    /// time the window becomes the active one. `open_settings` opens the settings window.
    pub fn new(
        core: Arc<dyn CoreLink>,
        store: SettingsStore,
        open_settings: impl Fn(&mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Home {
        // Enter starts a new screenshot, as in Snipping Tool.
        let new_focus = cx.focus_handle().tab_stop(true);
        new_focus.focus(window, cx);
        let scene = cx.new(|cx| SelectionScene::new(window, cx));
        let activation = cx.observe_window_activation(window, |home, window, cx| {
            if window.is_window_active() && home.shown {
                home.refresh(cx);
            }
        });
        // Ctrl+N, Ctrl+O and Ctrl+V work wherever the focus is in Home (even when a menu
        // just closed or global shortcuts are paused): taken before any element sees them.
        let this = window.window_handle();
        let me = cx.entity().downgrade();
        let ctrl_n = cx.intercept_keystrokes(move |e: &KeystrokeEvent, window, cx| {
            if window.window_handle() == this && e.keystroke.modifiers == Modifiers::control() {
                match e.keystroke.key.as_str() {
                    "n" => {
                        let _ = me.update(cx, |home, cx| {
                            if home.shown {
                                cx.stop_propagation();
                                home.capture(window, cx);
                            }
                        });
                    }
                    "o" => {
                        let _ = me.update(cx, |home, cx| {
                            if home.shown {
                                cx.stop_propagation();
                                home.pick_picture(window, cx);
                            }
                        });
                    }
                    "v" => {
                        let _ = me.update(cx, |home, cx| {
                            if home.shown {
                                cx.stop_propagation();
                                home.paste_picture(window, cx);
                            }
                        });
                    }
                    _ => {}
                }
            }
        });
        let updates = updates::shared(cx);
        let watch_updates = cx.observe(&updates, |home, _, cx| home.show_update(cx));
        let mut home = Home {
            core,
            store,
            open_settings: Rc::new(open_settings),
            recording: false,
            text: false,
            pins: true,
            clipboard: Rc::new(snip_win::clipboard_has_picture),
            clipboard_number: snip_win::clipboard_number,
            menu_keys: Rc::default(),
            new_focus,
            bar_focus: [cx.focus_handle(), cx.focus_handle()],
            updates,
            update: None,
            installed: false,
            question: false,
            waiting_for_answer: false,
            choices: Vec::new(),
            saving: false,
            not_saved: None,
            settings_focus: cx.focus_handle().tab_stop(true),
            shown: true,
            delay_ix: 0,
            remembered: ModeName::Rectangle,
            mode: None,
            paused: None,
            menu_pause: Cell::new(None),
            setup_done: None,
            waiting: None,
            bar_leaving: None,
            bar_last: None,
            bar_turns: 0,
            down: false,
            leaving: false,
            busy: false,
            key: None,
            print_screen: false,
            scene,
            hide: Arc::new(Dwm),
            // A test never opens the real dialog: it would wait for the user for ever.
            pick_file: if cfg!(feature = "test-hooks") {
                Arc::new(|_| None)
            } else {
                Arc::new(snip_win::open_picture_dialog)
            },
            dialog_open: false,
            drag_over: None,
            drag_preview: false,
            drop_phase: 0,
            drop_march: None,
            opening: None,
            open_gen: 0,
            open_problem: None,
            clipboard_bar_timer: None,
            open_gate: None,
            own_title_bar: true,
            _activation: activation,
            _ctrl_n: ctrl_n,
            _updates: watch_updates,
        };
        home.show_settings(cx);
        home.question = home.should_ask(cx);
        home.follow_updates(cx);
        // A job an earlier window started may be waiting, with nothing new to say.
        home.show_update(cx);
        home.ask_status(cx);
        home
    }

    /// Takes the window out of the picture with `hide` instead of DWM's cloak (tests).
    pub fn hide_with(mut self, hide: Arc<dyn Hide>) -> Home {
        self.hide = hide;
        self
    }

    /// Snapshot of Home's already-loaded settings store so Settings can be created without a
    /// redundant synchronous disk read on the UI thread.
    pub(crate) fn store_snapshot(&self) -> SettingsStore {
        self.store.clone_snapshot()
    }

    /// Asks `has_picture` instead of the clipboard whether it holds a picture (tests, which
    /// never look at the user's clipboard).
    pub fn clipboard_with(mut self, has_picture: impl Fn() -> bool + 'static) -> Home {
        self.clipboard = Rc::new(has_picture);
        self.clipboard_number = || 1;
        self
    }

    /// Opens Windows' file dialog with `picker` instead of the real shell dialog (tests).
    pub fn pick_file_with(
        mut self,
        picker: impl Fn(isize) -> Option<PathBuf> + Send + Sync + 'static,
    ) -> Home {
        self.pick_file = Arc::new(picker);
        self
    }

    /// Waits on `gate` before sending an open-picture request to Core (tests for the 400 ms
    /// "Opening …" threshold without blocking GPUI's single-threaded test executor).
    pub fn open_wait_with(mut self, gate: async_channel::Receiver<()>) -> Home {
        self.open_gate = Some(gate);
        self
    }

    /// Drives the drag-over state directly for hidden-desktop visual captures.
    pub fn set_drag_preview(&mut self, kind: Option<DragKind>, cx: &mut Context<Self>) {
        self.drag_preview = kind.is_some();
        self.set_drag_over(kind, cx);
    }

    /// Shows an [`OpenProblem`] bar directly (or clears it) for hidden-desktop visual captures.
    pub fn set_open_problem_preview(
        &mut self,
        problem: Option<OpenProblem>,
        cx: &mut Context<Self>,
    ) {
        self.change(|home| home.open_problem = problem, cx);
    }

    /// Shows the slow "Opening <name>…" stage state directly for hidden-desktop visual captures.
    pub fn set_opening_preview(&mut self, name: Option<SharedString>, cx: &mut Context<Self>) {
        self.opening = name.map(|n| Opening {
            name: crate::open_picture::short_file_name(&n).into(),
            shown: true,
        });
        cx.notify();
    }

    /// Current open-picture problem bar, if any (for tests).
    pub fn open_problem(&self) -> Option<&OpenProblem> {
        self.open_problem.as_ref()
    }

    /// Current drag-over classification, if any (for tests).
    pub fn drag_over(&self) -> Option<DragKind> {
        self.drag_over
    }

    /// Whether the slow "Opening …" stage line is visible (for tests).
    pub fn showing_opening(&self) -> bool {
        self.opening.as_ref().is_some_and(|o| o.shown)
    }

    /// Whether the settings leave the question open.
    fn should_ask(&mut self, cx: &mut Context<Self>) -> bool {
        if let Some(done) = OnlineWrite::pending(cx) {
            if !self.waiting_for_answer {
                self.waiting_for_answer = true;
                cx.spawn(async move |home, cx| {
                    let _ = done.recv().await;
                    let _ = home.update(cx, |home, cx| {
                        home.waiting_for_answer = false;
                        home.refresh(cx);
                    });
                })
                .detach();
            }
            return false;
        }
        self.store.get().general.online == Online::Ask
            && !matches!(self.not_saved, Some((_, Choice::Online(false))))
    }

    /// Takes what the window shows from the settings.
    fn show_settings(&mut self, cx: &mut Context<Self>) {
        let s = self.store.get();
        self.recording = s.recording_offered();
        self.text = s.text.enabled;
        self.pins = s.screenshots.pins;
        self.menu_keys = Rc::new(s.shortcuts.menu_keys());
        self.remembered = s.screenshots.mode;
        let shown = self.shown_mode();
        self.scene.update(cx, |sc, cx| sc.set_mode(shown, cx));
        let k = &s.shortcuts;
        self.key = k
            .take_screenshot_key
            .then(|| k.screenshot.to_string().into());
        self.print_screen = k.take_print_screen;
    }

    /// Whether the window shows this view; while it shows Settings, Ctrl+N is Settings' and
    /// Home's 64 ms stage march timer is paused immediately.
    pub(crate) fn set_shown(&mut self, shown: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.shown = shown;
        self.scene
            .update(cx, |sc, cx| sc.set_shown(shown, window, cx));
    }

    /// Whether the stage scene's 64 ms march timer is currently active.
    pub fn scene_ticking(&self, cx: &App) -> bool {
        self.scene.read(cx).is_ticking()
    }

    /// Returns keyboard focus to the button that opens Settings.
    pub(crate) fn focus_settings(&self, window: &mut Window, cx: &mut App) {
        window.focus(&self.settings_focus, cx);
    }

    /// The window became the active one, or came back from Settings: the settings and
    /// Core's state may have changed meanwhile (in Settings, from the tray).
    pub(crate) fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.store.reload() {
            self.show_settings(cx);
        }
        let ask = self.should_ask(cx);
        if ask != self.question {
            self.change(|home| home.question = ask, cx);
        }
        self.follow_updates(cx);
        self.ask_status(cx);
    }

    /// Hands the updates the switch as the settings have it; this window is in front.
    fn follow_updates(&mut self, cx: &mut Context<Self>) {
        self.updates.update(cx, |u, cx| {
            u.follow(&self.store, cx);
            u.window_in_front(&self.core, cx);
        });
    }

    pub(crate) fn announce_update(&mut self, cx: &mut Context<Self>) {
        self.change(|home| home.installed = true, cx);
    }

    /// The updates changed: their bar, if any.
    fn show_update(&mut self, cx: &mut Context<Self>) {
        let (update, off) = {
            let updates = self.updates.read(cx);
            (updates.bar(), *updates.now() == Now::Off)
        };
        // The switch was turned on in Settings: that answers the question.
        let question = self.question && off;
        if self.update != update || self.question != question {
            self.change(
                |home| {
                    home.update = update;
                    home.question = question;
                },
                cx,
            );
        }
    }

    /// Allow (`yes`) or No thanks.
    fn answer(&mut self, yes: bool, cx: &mut Context<Self>) {
        self.change(|home| home.question = false, cx);
        self.save(Choice::Online(yes), cx);
    }

    /// Not now: this version's bar goes, for good.
    fn not_now(&mut self, cx: &mut Context<Self>) {
        if let Some(Now::Available { version, .. } | Now::Ready { version }) = self.update.clone() {
            self.updates
                .update(cx, |u, cx| u.put_away(version.clone(), cx));
            self.save(Choice::NotNow(version), cx);
        }
    }

    /// Writes `choice` off the UI thread, after those already on their way.
    fn save(&mut self, choice: Choice, cx: &mut Context<Self>) {
        self.choices.push(choice);
        self.write_choices(cx);
    }

    fn write_choices(&mut self, cx: &mut Context<Self>) {
        if self.saving || self.choices.is_empty() {
            return;
        }
        let choice = self.choices.remove(0);
        let path = self.store.path();
        let fallback = self.store.saved().clone();
        self.saving = true;
        // The write outlives the window: closing it right after a click keeps the answer.
        let home = cx.entity();
        let order = OnlineWrite::begin(cx);
        crate::app::write_started(cx);
        cx.spawn(async move |_, cx| {
            let written = order.await;
            let made = choice.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    let path = path.ok_or_else(unknown_folder)?;
                    write_change(&path, fallback, |s| made.apply(s))
                })
                .await;
            let saved = result.is_ok();
            home.update(cx, |home, cx| home.written(choice, result, cx));
            drop(written);
            cx.update(|cx| crate::app::write_finished(saved, cx));
        })
        .detach();
    }

    fn written(
        &mut self,
        choice: Choice,
        result: Result<(Settings, bool), snip_settings::WriteError>,
        cx: &mut Context<Self>,
    ) {
        self.saving = false;
        match result {
            Ok((settings, wrote)) => {
                // A refresh while the reply waited can already have
                // read a later explicit answer. Resolve that conflict
                // from the file before handing the switch to updates.
                let current = self.store.saved().general.online;
                let recheck = current != Online::Ask && current != settings.general.online;
                self.store.settle((!recheck).then_some(settings), &[]);
                if wrote {
                    self.store.tell_changed();
                }
                self.follow_updates(cx);
            }
            Err(e) => {
                warn!("home: {choice:?} not written: {e}");
                let problem = settings_not_written(crate::settings::NOT_SAVED, &e);
                self.change(
                    |home| {
                        home.question |= choice == Choice::Online(true);
                        home.not_saved = Some((problem, choice));
                    },
                    cx,
                );
            }
        }
        self.write_choices(cx);
    }

    /// The "not saved" bar's Try again. Allow is asked anew: the user may have said no since.
    fn save_again(&mut self, cx: &mut Context<Self>) {
        if let Some((_, choice)) = self.not_saved.clone() {
            self.change(|home| home.not_saved = None, cx);
            if choice != Choice::Online(true) {
                self.save(choice, cx);
            }
        }
    }

    /// Asks Core's state off the UI thread, starting Core if it does not answer; one ask at
    /// a time (the opening's and the first activation's are one).
    fn ask_status(&mut self, cx: &mut Context<Self>) {
        let pauses = Pauses::current(cx);
        let request = HomeRequest::Status(pauses.generation);
        if self.waiting == Some(request) {
            return;
        }
        self.waiting = Some(request);
        let link = Arc::clone(&self.core);
        cx.spawn(async move |home, cx| {
            let status = cx
                .background_executor()
                .spawn(async move {
                    pauses.wait().await;
                    reach(&*link)
                })
                .await;
            let _ = home.update(cx, |home, cx| {
                if home.waiting != Some(request) {
                    return;
                }
                home.waiting = None;
                home.show_status(status, cx);
                // Try again comes back even when nothing else changed: the one thing drawn
                // from `waiting`, on the "not running" bar wherever it shows (there, fading
                // out, sliding away). Any other change has redrawn the window already
                // (`show_status`); with no such bar a reply that changes nothing redraws
                // nothing (one whole window's frame saved per activation).
                let not_running = Some(Bar::NotRunning);
                if home.down || home.bar_leaving == not_running || home.bar_last == not_running {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// "Not running"'s Try again: starts Core and asks its state again; the bar goes once
    /// it answers.
    fn try_again(&mut self, cx: &mut Context<Self>) {
        self.ask_status(cx);
        cx.notify();
    }

    /// The bar shown now, if any.
    fn current_bar(&self) -> Option<Bar> {
        if self.down {
            return Some(Bar::NotRunning);
        }
        if let Some(problem) = &self.open_problem {
            return Some(Bar::OpenProblem(problem.clone()));
        }
        if self.setup_done == Some(false) {
            return Some(Bar::Setup);
        }
        if self.paused == Some(true) {
            // The one install notice also says the shortcuts are paused.
            // Dismiss brings back Resume without changing the shortcut state.
            return Some(if self.installed {
                Bar::Updated
            } else {
                Bar::Paused
            });
        }
        if let Some((problem, _)) = &self.not_saved {
            return Some(Bar::NotSaved(*problem));
        }
        // Until Core has answered, one of the bars above may still be due.
        if self.paused.is_none() || self.setup_done.is_none() {
            return None;
        }
        if self.question {
            return Some(Bar::Online);
        }
        if self.installed {
            return Some(Bar::Updated);
        }
        self.update.clone().map(Bar::Update)
    }

    /// Changes the state with `f`: a bar that comes slides in, one that goes slides away
    /// ([`Home::bar`]), and one replaced by another fades out under it.
    fn change(&mut self, f: impl FnOnce(&mut Home), cx: &mut Context<Self>) {
        let before = self.current_bar();
        f(self);
        let after = self.current_bar();
        let stays = match (&before, &after) {
            (Some(before), Some(after)) => before.stays_as(after),
            (before, after) => before == after,
        };
        if stays {
            self.bar_last = after.or(self.bar_last.take());
        } else {
            self.bar_turns = self.bar_turns.wrapping_add(1);
            let swapped = before.is_some() && after.is_some();
            self.bar_last = after.clone().or(before.clone());
            // Without animations the old bar is simply gone.
            self.bar_leaving = if swapped && !cx.reduce_motion() {
                before
            } else {
                None
            };
            if self.bar_leaving.is_some() {
                let turn = self.bar_turns;
                // Kept as long as it fades under the bar that replaces it.
                let fade = crate::widgets::motion::HOVER_FADE;
                cx.spawn(async move |home, cx| {
                    cx.background_executor().timer(fade).await;
                    let _ = home.update(cx, |home, cx| {
                        if home.bar_turns == turn {
                            home.bar_leaving = None;
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
        }
        cx.notify();
    }

    /// Keeps the keyboard's place as the bars change: with the bar's focused button gone, its
    /// first one has the focus, and with none left, New.
    fn keep_focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        let buttons = self.current_bar().map_or(0, |bar| bar.buttons());
        let lost = self
            .bar_focus
            .iter()
            .skip(buttons)
            .any(|focus| focus.is_focused(window));
        if lost {
            let [first, _] = &self.bar_focus;
            let to = if buttons > 0 { first } else { &self.new_focus };
            window.focus(to, cx);
        }
    }

    /// The mode shown as chosen.
    fn shown_mode(&self) -> ModeName {
        self.mode.unwrap_or(self.remembered)
    }

    /// A mode chosen here, in the bar or in New's options.
    fn choose_mode(&mut self, mode: ModeName, cx: &mut Context<Self>) {
        self.mode = Some(mode);
        self.scene.update(cx, |sc, cx| sc.set_mode(mode, cx));
        cx.notify();
    }

    /// A delay chosen here, in the delay list or in New's options.
    fn choose_delay(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < DELAYS.len() {
            self.delay_ix = ix;
            cx.notify();
        }
    }

    /// Chosen delay in seconds.
    fn delay_seconds(&self) -> u8 {
        DELAYS.get(self.delay_ix).map_or(0, |(s, _)| *s)
    }

    /// New (its own part, or Ctrl+N): a screenshot with the chosen mode and delay.
    fn capture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.capture_via(Via::New, window, cx);
    }

    /// New's options: New screenshot, as New does.
    fn capture_from_options(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.capture_via(Via::Options, window, cx);
    }

    fn capture_via(&mut self, via: Via, window: &mut Window, cx: &mut Context<Self>) {
        let request = Request::Capture {
            mode: self.mode,
            delay_seconds: self.delay_seconds(),
        };
        self.leave(request, via, window, cx);
    }

    /// New recording: a recording in the chosen mode.
    fn record(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mode = self.mode;
        let request = Request::Record { mode };
        self.leave(request, Via::Options, window, cx);
    }

    /// Text extractor.
    fn extract_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.leave(Request::TextExtractor, Via::Options, window, cx);
    }

    fn can_open(&self) -> bool {
        !self.leaving && !self.dialog_open && self.opening.is_none()
    }

    /// Opens Windows' file dialog (button left of gear, New's menu row, Ctrl+O, or "Open another").
    fn pick_picture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_open() {
            return;
        }
        self.dialog_open = true;
        let owner = crate::app::hwnd(window).unwrap_or(0);
        let picker = Arc::clone(&self.pick_file);
        cx.spawn_in(window, async move |home, cx| {
            let chosen = cx
                .background_executor()
                .spawn(async move { (picker)(owner) })
                .await;
            let _ = home.update_in(cx, |home, window, cx| {
                home.dialog_open = false;
                if let Some(path) = chosen {
                    home.open_path(path, window, cx);
                }
            });
        })
        .detach();
    }

    /// Updates the drag-over state when OS files move over Home.
    fn on_drag_kind(&mut self, kind: DragKind, cx: &mut Context<Self>) {
        self.set_drag_over((self.shown && self.can_open()).then_some(kind), cx);
    }

    /// Handles OS files dropped onto Home.
    fn on_drop_paths(
        &mut self,
        paths: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drag_preview = false;
        self.set_drag_over(None, cx);
        if !self.shown || !self.can_open() {
            return;
        }
        let list = paths.paths();
        if list.is_empty() {
            return;
        }
        if list.len() > 1 {
            self.clipboard_bar_timer = None;
            self.change(|home| home.open_problem = Some(OpenProblem::ManyFiles), cx);
            return;
        }
        self.open_path(list[0].clone(), window, cx);
    }

    /// Sets `drag_over`, keeping the scene's marks and the accent drop frame's march in sync.
    fn set_drag_over(&mut self, kind: Option<DragKind>, cx: &mut Context<Self>) {
        if self.drag_over == kind {
            return;
        }
        self.drag_over = kind;
        let dragging = kind.is_some();
        self.scene
            .update(cx, |sc, cx| sc.set_dragging(dragging, cx));
        if kind == Some(DragKind::Good) && !cx.reduce_motion() {
            if self.drop_march.is_none() {
                self.drop_march = Some(cx.spawn(async move |home, cx| {
                    loop {
                        cx.background_executor().timer(DROP_MARCH_STEP).await;
                        let keep = home.update(cx, |home, cx| {
                            if home.drag_over == Some(DragKind::Good) && !cx.reduce_motion() {
                                home.drop_phase = (home.drop_phase + 1) % DROP_DASH_PERIOD;
                                cx.notify();
                                true
                            } else {
                                home.drop_march = None;
                                false
                            }
                        });
                        if !matches!(keep, Ok(true)) {
                            break;
                        }
                    }
                }));
            }
        } else {
            self.drop_march = None;
        }
        cx.notify();
    }

    /// Opens `path` in Core's editor. Home stays open until Core confirms the editor opened,
    /// shows "Opening <name>…" only past 400 ms, and shows the matching InfoBar on failure.
    pub fn open_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_open() {
            return;
        }
        let name = display_file_name(&path);
        if !supported_picture_extension(&path) {
            self.clipboard_bar_timer = None;
            self.change(
                |home| home.open_problem = Some(OpenProblem::UnsupportedKind(name)),
                cx,
            );
            return;
        }
        let path_str = path.to_string_lossy().into_owned();
        self.send_open(name, Request::OpenPicture { path: path_str }, window, cx);
    }

    /// Ctrl + V in Home: asks Core to open the picture on the clipboard in the editor.
    fn paste_picture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_open() {
            return;
        }
        self.send_open(
            SharedString::new_static("picture"),
            Request::OpenClipboard {
                sequence: (self.clipboard_number)(),
            },
            window,
            cx,
        );
    }

    /// Common path for opening a picture file or clipboard picture through Core.
    fn send_open(
        &mut self,
        name: SharedString,
        request: Request,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_drag_over(None, cx);
        self.open_gen = self.open_gen.wrapping_add(1);
        let seq = self.open_gen;
        self.clipboard_bar_timer = None;
        self.change(
            |home| {
                home.open_problem = None;
                home.opening = Some(Opening {
                    name: name.clone(),
                    shown: false,
                });
            },
            cx,
        );
        // Only show "Opening <name>…" if Core hasn't answered within 400 ms.
        cx.spawn(async move |home, cx| {
            cx.background_executor().timer(BUSY_AFTER).await;
            let _ = home.update(cx, |home, cx| {
                if home.open_gen == seq
                    && let Some(opening) = home.opening.as_mut()
                {
                    opening.shown = true;
                    cx.notify();
                }
            });
        })
        .detach();

        let core = Arc::clone(&self.core);
        let gate = self.open_gate.clone();
        cx.spawn_in(window, async move |home, cx| {
            if let Some(gate) = gate {
                let _ = gate.recv().await;
            }
            let reply = cx
                .background_executor()
                .spawn(async move {
                    if !core.start_if_needed() {
                        return Err(IpcError::NoServer);
                    }
                    core.send_with_timeout(request, OPEN_TIMEOUT_MS)
                })
                .await;
            let _ = home.update_in(cx, |home, window, cx| {
                if home.open_gen != seq {
                    return;
                }
                home.opening = None;
                let replied = reply.is_ok();
                let problem = match reply {
                    Ok(Reply::Ok) => {
                        window.remove_window();
                        return;
                    }
                    Ok(Reply::OpenFailed { error }) => {
                        let problem = OpenProblem::from_failure(name, error);
                        if matches!(
                            problem,
                            OpenProblem::NoClipboardPicture | OpenProblem::ClipboardChanged
                        ) {
                            let hint = problem.clone();
                            home.clipboard_bar_timer = Some(cx.spawn(async move |home, cx| {
                                cx.background_executor().timer(CLIPBOARD_BAR_HOLD).await;
                                let _ = home.update(cx, |home, cx| {
                                    if home.open_gen == seq
                                        && home.open_problem.as_ref() == Some(&hint)
                                    {
                                        home.change(|h| h.open_problem = None, cx);
                                    }
                                });
                            }));
                        }
                        problem
                    }
                    Err(IpcError::NoServer) => {
                        home.change(|h| h.down = true, cx);
                        return;
                    }
                    Err(IpcError::Timeout) => {
                        warn!("home: opening picture timed out");
                        OpenProblem::TimedOut(name)
                    }
                    Ok(Reply::Refused { reason }) => {
                        warn!("home: Core refused open picture: {reason}");
                        if reason.contains("too long") {
                            OpenProblem::TimedOut(name)
                        } else {
                            OpenProblem::Busy(name)
                        }
                    }
                    Ok(_) | Err(_) => OpenProblem::Busy(name),
                };
                home.change(
                    |h| {
                        if replied {
                            h.down = false;
                        }
                        h.open_problem = Some(problem);
                    },
                    cx,
                );
            });
        })
        .detach();
    }

    /// Pin from clipboard: sent to Core (started if need be); the window stays, and the pin
    /// shows over it. Without Core the window says so.
    fn pin_clipboard(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let core = Arc::clone(&self.core);
        cx.spawn(async move |home, cx| {
            let sent = cx
                .background_executor()
                .spawn(async move {
                    core.start_if_needed()
                        .then(|| core.send(Request::PinClipboard))
                })
                .await;
            match sent {
                None => {
                    let _ = home.update(cx, |home, cx| home.change(|home| home.down = true, cx));
                }
                Some(Ok(Reply::Refused { reason })) => {
                    warn!("home: Core refused PinClipboard: {reason}");
                }
                Some(Ok(_)) => {}
                Some(Err(e)) => warn!("home: PinClipboard not sent: {e:?}"),
            }
        })
        .detach();
    }

    /// Makes sure Core runs, then closes the window and sends `request` once it is gone.
    /// Without Core the window stays and says so. `via`: the control used.
    fn leave(&mut self, request: Request, via: Via, window: &mut Window, cx: &mut Context<Self>) {
        if self.leaving {
            return;
        }
        self.leaving = true;
        // A slow start says so on New, when New was used; a quick one shows nothing.
        if via.says_starting() {
            cx.spawn(async move |home, cx| {
                cx.background_executor().timer(BUSY_AFTER).await;
                let _ = home.update(cx, |home, cx| {
                    if home.leaving {
                        home.busy = true;
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        let core = Arc::clone(&self.core);
        let hide = Arc::clone(&self.hide);
        cx.spawn_in(window, async move |home, cx| {
            let link = Arc::clone(&core);
            let up = cx
                .background_executor()
                .spawn(async move { link.start_if_needed() })
                .await;
            if up {
                let _ = cx.update(|window, cx| send_once_gone(core, request, hide, window, cx));
            } else {
                let _ = home.update(cx, |home, cx| {
                    home.change(
                        |home| {
                            home.leaving = false;
                            home.busy = false;
                            home.down = true;
                        },
                        cx,
                    );
                });
            }
        })
        .detach();
    }

    /// Pauses or resumes the shortcuts: shows the new state at once, sends `Pause` or
    /// `Resume`, then shows the state Core reports.
    fn set_paused(&mut self, pause: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.show_paused(Some(pause), cx);
        let (generation, command) =
            Pauses::change(Arc::clone(&self.core), pause, |core| core.status(), cx);
        let request = HomeRequest::Pause(generation);
        self.waiting = Some(request);
        cx.spawn_in(window, async move |home, cx| {
            let status = cx.background_executor().spawn(command).await;
            let _ = home.update(cx, |home, cx| {
                if home.waiting == Some(request) {
                    home.waiting = None;
                    home.show_status(status, cx);
                }
            });
        })
        .detach();
    }

    /// Shows `paused`; the bar fades out when the shortcuts come back.
    fn show_paused(&mut self, paused: Option<bool>, cx: &mut Context<Self>) {
        self.change(|home| home.paused = paused, cx);
    }

    /// Shows Core's state, or that Core can't be reached.
    fn show_status(&mut self, status: Option<Reply>, cx: &mut Context<Self>) {
        let (down, paused, setup_done) = match status {
            Some(Reply::Status {
                paused,
                first_run_done,
                ..
            }) => (false, Some(paused), Some(first_run_done)),
            _ => (true, None, None),
        };
        if let Some(done) = setup_done {
            crate::app::note_setup_status(done, cx);
        }
        if self.down == down && self.paused == paused && self.setup_done == setup_done {
            return;
        }
        // The first frame already shows enabled shortcuts. A normal first
        // reply changes only the switch inside More, built when the menu
        // opens. An open menu, a warning or a question still needs a frame.
        if self.paused.is_none()
            && self.setup_done.is_none()
            && !self.down
            && paused == Some(false)
            && setup_done == Some(true)
            && !self.question
            && !self.installed
            && self.update.is_none()
            && self.menu_pause.get().is_none()
        {
            self.paused = paused;
            self.setup_done = setup_done;
            return;
        }
        self.change(
            |home| {
                home.down = down;
                home.paused = paused;
                home.setup_done = setup_done;
            },
            cx,
        );
    }

    /// Home's host owns the title bar while the menu can be showing.
    pub(crate) fn menu_needs_refresh(&self) -> bool {
        self.menu_pause.get().is_some_and(|p| p != self.paused)
    }

    /// Tells Home whether it owns the window's TitleBar (`false` when hosted by `MainWindow`).
    pub(crate) fn set_own_title_bar(&mut self, own: bool) {
        self.own_title_bar = own;
    }

    /// The compact `32×28` `…` (More) button for Home's 32-DIP integrated title bar.
    pub(crate) fn title_more(&self, cx: &mut Context<Self>) -> AnyElement {
        self.more_button(true, cx)
    }

    /// Home's balanced 44-DIP command bar inside the top of the unified `LayerOnMicaBaseAlt`
    /// sheet: `[+ New v]` + `[Rect | Win | Full | Freeform]` on the left, open breathing space
    /// in the middle, and lifted `[No delay v]` plus the Settings gear right-aligned on the right
    /// (separated from the stage below by a whisper-light 1 px divider).
    fn command_bar(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let shown = self.shown_mode();
        let selected = MODES.iter().position(|(m, _)| *m == shown).unwrap_or(0);
        let home = cx.entity().downgrade();
        let modes = MODES.iter().fold(
            Segmented::new("modes", MODE_NAME).selected(selected),
            |seg, (m, label)| {
                seg.segment(Segment {
                    icon: mode_icon(*m),
                    label,
                    selector: mode_selector(*m),
                })
            },
        );
        let modes = modes.on_select(move |ix, _, cx| {
            if let Some((m, _)) = MODES.get(ix) {
                let _ = home.update(cx, |h, cx| h.choose_mode(*m, cx));
            }
        });
        let new = self.new_button(window, cx);
        let delay = self.delay_combo(cx);
        let open_btn = self.open_button(cx);
        let gear = self.settings_button(cx);
        let fallback_more = (!NATIVE_CAPTION).then(|| self.more_button(false, cx));
        div()
            .flex()
            .flex_none()
            .w_full()
            .h(px(BAR_H))
            .px(px(16.0))
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .debug_selector(|| COMMAND_BAR_SELECTOR.into())
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(8.0))
                    .child(new)
                    .child(
                        div()
                            .flex_none()
                            .w(px(1.0))
                            .h(px(18.0))
                            .mx(px(2.0))
                            .bg(palette(cx).divider),
                    )
                    .child(div().debug_selector(|| MODE_SELECTOR.into()).child(modes)),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(8.0))
                    .child(delay)
                    .child(open_btn)
                    .child(gear)
                    .when_some(fallback_more, |this, more| this.child(more)),
            )
            .into_any_element()
    }

    /// Subtle 32x32 "Open a picture" button left of the Settings gear (choice 5A).
    fn open_button(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id("home-open-tip")
            .flex_none()
            .tooltip(tip(OPEN_PICTURE_TIP))
            .tooltip_show_delay(tip_delay_in(cx))
            .child(
                PushButton::new(OPEN_PICTURE_SELECTOR)
                    .kind(ButtonKind::Subtle)
                    .icon(glyph::FOLDER_OPEN)
                    .accessible_label(OPEN_PICTURE)
                    .test_selector(OPEN_PICTURE_SELECTOR)
                    .on_click(cx.listener(|home, _, window, cx| home.pick_picture(window, cx))),
            )
            .into_any_element()
    }

    /// Settings, where a new user looks first: a subtle 32x32 gear at the command bar's right
    /// end, after the delay, and the only way to Settings from Home (the user, 2026-12-10: once in
    /// "…" as well was one too many).
    fn settings_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let open = Rc::clone(&self.open_settings);
        div()
            .id("home-settings-tip")
            .flex_none()
            .tooltip(tip(SETTINGS))
            .tooltip_show_delay(tip_delay_in(cx))
            .child(
                PushButton::new(SETTINGS_SELECTOR)
                    .focus(&self.settings_focus)
                    .kind(ButtonKind::Subtle)
                    .icon(glyph::SETTINGS)
                    .accessible_label(SETTINGS)
                    .test_selector(SETTINGS_SELECTOR)
                    .on_click(move |_, window, cx| open(window, cx)),
            )
            .into_any_element()
    }

    /// New, split: the accent button and the chevron that opens New's options.
    fn new_button(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let ring = shows_focus(&self.new_focus, window);
        let veil = accent_veil(&p);
        let (hover, lit) = hover_fade(&ElementId::from("new"), window, cx);
        let pressed_state = window.use_keyed_state("new-pressed", cx, |_, _| false);
        let pressed = *pressed_state.read(cx);
        let p_click = pressed_state.clone();
        let delay = tip_delay_in(cx);
        // While Core starts slowly, "+ New" swaps to "Starting…" (a button's content swap).
        let busy = self.busy;
        let (first, second) = swap_strengths(&ElementId::from("new"), busy, window, cx);
        let home = cx.entity().downgrade();
        let offer = Offer {
            recording: self.recording,
            text: self.text,
            pins: self.pins,
            clipboard: Rc::clone(&self.clipboard),
            keys: Rc::clone(&self.menu_keys),
            paused: self.paused == Some(true),
        };
        // Accent surface with crisp bottom bevel (`accent_surface`), flattening cleanly on press
        // just like `PushButton` (`ButtonKind::Accent`).
        accent_surface(div(), &p)
            .when(pressed, |this| {
                this.border_color(gpui::transparent_black())
                    .shadow(Vec::new())
            })
            .relative()
            .flex()
            .flex_none()
            .h(px(32.0))
            .rounded(px(RADIUS_CONTROL))
            .text_color(p.on_accent)
            .child(
                div()
                    .id("new")
                    .relative()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .h_full()
                    .pl(px(11.0))
                    .pr(px(11.0))
                    .rounded_l(px(RADIUS_CONTROL))
                    .type_body()
                    .cursor_pointer()
                    .role(Role::Button)
                    .aria_label(if busy { STARTING } else { NEW_NAME })
                    .aria_keyshortcuts("Ctrl+N")
                    .debug_selector(|| NEW_SELECTOR.into())
                    .tooltip(tip(NEW_TIP))
                    .tooltip_show_delay(delay)
                    .track_focus(&self.new_focus)
                    .on_hover(set_hover(hover))
                    .map(|this| track_pressed(this, &pressed_state))
                    .when(pressed, |this| {
                        this.bg(veil.opacity(ACCENT_PRESS))
                            .text_color(p.on_accent_pressed)
                    })
                    .when(!pressed && lit > 0.0, |this| {
                        this.bg(veil.opacity(ACCENT_HOVER * lit))
                    })
                    .active(|s| {
                        s.bg(veil.opacity(ACCENT_PRESS))
                            .text_color(p.on_accent_pressed)
                    })
                    .on_click(cx.listener(move |home, _, window, cx| {
                        clear_pressed(&p_click, window, cx, false);
                        home.capture(window, cx);
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .when(first < 1.0, |this| this.opacity(first))
                            .child(glyph(ADD, 14.0))
                            .child(NEW),
                    )
                    // Over the whole button, padding included: "Starting…" is a little
                    // wider than "+ New".
                    .when(second > 0.0, |this| {
                        this.child(
                            div()
                                .absolute()
                                .inset_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .whitespace_nowrap()
                                .opacity(second)
                                .child(STARTING),
                        )
                    })
                    .when(ring, |this| this.child(focus_ring(RADIUS_CONTROL, &p))),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(1.0))
                    .h_full()
                    .bg(p.on_accent.opacity(if p.dark { 0.2 } else { 0.26 })),
            )
            .child(
                MenuButton::new("new-options", CHEVRON_DOWN, NEW_OPTIONS)
                    .kind(MenuButtonKind::SplitAccent)
                    .debug_selector(|| NEW_OPTIONS_SELECTOR.into())
                    .facet_menu(Anchor::TopLeft, menu::COMMAND_WIDTH, move |_| {
                        new_options_entries(&home, &offer)
                    }),
            )
            .into_any_element()
    }

    /// The "…" menu: the tray's Shortcuts switch (pauses or resumes them; the menu stays
    /// open as it turns), and Quit. Settings is the gear on the command bar. When hosted in the 32-DIP title bar (`in_title_bar`),
    /// uses compact `32×28` sizing (`14 px` glyph) and inactive-window dimming.
    fn more_button(&self, in_title_bar: bool, cx: &mut Context<Self>) -> AnyElement {
        let home = cx.entity().downgrade();
        self.menu_pause.set(None);
        let paused = self.paused;
        let core = Arc::clone(&self.core);
        let mut btn = MenuButton::new("more", MORE, MORE_NAME);
        if in_title_bar {
            btn = btn.compact().dim_when_inactive();
        }
        btn.debug_selector(|| MORE_SELECTOR.into())
            .facet_menu(Anchor::TopRight, menu::MORE_WIDTH, move |cx| {
                let toggle = home.clone();
                // The state shown now, which a turn of the switch changes at once.
                let paused = home.upgrade().map_or(paused, |h| {
                    let home = h.read(cx);
                    home.menu_pause.set(Some(home.paused));
                    home.paused
                });
                vec![
                    MenuEntry::Item(
                        MenuItem::new(SHORTCUTS)
                            .glyph(glyph::KEYBOARD)
                            .switch(paused == Some(false))
                            .disabled(paused.is_none())
                            .test_selector(SHORTCUTS_SELECTOR)
                            .on_select(move |window, cx| {
                                let _ = toggle.update(cx, |h, cx| {
                                    let pause = h.paused != Some(true);
                                    h.set_paused(pause, window, cx);
                                });
                            }),
                    ),
                    MenuEntry::Separator,
                    // Core asks about unsaved editors before it ends; this window closes.
                    MenuEntry::Item(MenuItem::new(QUIT).glyph(glyph::POWER).on_select({
                        let core = Arc::clone(&core);
                        move |window, cx| {
                            let core = Arc::clone(&core);
                            window.remove_window();
                            cx.spawn(async move |cx| {
                                let sent = cx
                                    .background_executor()
                                    .spawn(async move { core.send(Request::Quit) })
                                    .await;
                                if let Err(e) = sent {
                                    warn!("quit not sent: {e:?}");
                                }
                                cx.update(crate::app::quit);
                            })
                            .detach();
                        }
                    })),
                ]
            })
            .into_any_element()
    }

    /// The delay, as a Facet drop-down opening over its field with a sweeping dial and an
    /// armed accent wash while a delay is set. Items are built lazily only while the list is open.
    fn delay_combo(&self, cx: &mut Context<Self>) -> AnyElement {
        let secs = self.delay_seconds();
        let label = DELAYS
            .get(self.delay_ix)
            .map(|(_, label)| SharedString::new_static(label));
        let home = cx.entity().downgrade();
        FacetSelect::new("home-delay", DELAY_NAME)
            .quiet()
            .anchor(Anchor::TopRight)
            .tnum()
            .selected(Some(self.delay_ix))
            .armed(secs > 0)
            .dial(delay_fraction(secs))
            .test_selector(DELAY_SELECTOR)
            .lazy_items(label, move |_| {
                DELAYS
                    .iter()
                    .enumerate()
                    .map(|(ix, (s, label))| {
                        let home = home.clone();
                        MenuItem::new(*label)
                            .dial(delay_fraction(*s))
                            .on_select(move |_, cx| {
                                let _ = home.update(cx, |h, cx| h.choose_delay(ix, cx));
                            })
                    })
                    .collect()
            })
            .into_any_element()
    }

    /// The stage words shown right now (rest, dragging, wrong kind, or slow "Opening …").
    fn stage_words(&self) -> StageWords {
        if let Some(kind) = self.drag_over {
            return match kind {
                DragKind::Good => StageWords::Drop,
                DragKind::Wrong => StageWords::WrongKind,
            };
        }
        if let Some(opening) = &self.opening
            && opening.shown
        {
            return StageWords::Opening(opening.name.clone());
        }
        StageWords::Rest
    }

    /// The stage: the scene, the headline and the keys, centred; while an InfoBar shows over
    /// its top, the block moves to 12 below it (250 ms), so the bar never touches the scene.
    fn stage(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let paused = self.paused == Some(true);
        // The keys dim while paused as keycaps dim everywhere (167 ms, decelerate).
        let keys_alpha = transition(
            "home-keys-dim",
            if paused { keycap::PAUSED } else { 1.0 },
            Transition::new(FADE_IN).easing(decelerate()),
            window,
            cx,
        );
        // Scene dims to 38 % while dragging a file over Home (167 ms, decelerate).
        let scene_alpha = transition(
            "home-scene-drag",
            if self.drag_over.is_some() {
                0.38_f32
            } else {
                1.0
            },
            Transition::new(FAST).easing(decelerate()),
            window,
            cx,
        );
        // Drop frame expands from the scene's selection to 13 DIP inside the sheet (250 ms, glide)
        // and fades in/out over 83 ms linear, reversing smoothly from wherever it got to.
        let good_drag = self.drag_over == Some(DragKind::Good);
        let drop_expand = transition(
            "home-drop-expand",
            if good_drag { 1.0_f32 } else { 0.0 },
            glide(NORMAL),
            window,
            cx,
        );
        let drop_alpha = transition(
            "home-drop-alpha",
            if good_drag { 1.0_f32 } else { 0.0 },
            Transition::new(HOVER_FADE),
            window,
            cx,
        );

        let rest_keys = || {
            let row = || div().flex().items_center().gap(px(10.0));
            let mut global = row().opacity(keys_alpha);
            if let Some(key) = &self.key {
                let key_for_sel = key.clone();
                global = global.child(
                    div()
                        .debug_selector(move || keys_selector(&key_for_sel))
                        .child(Keycaps::new(keys_of(key))),
                );
            }
            if self.print_screen {
                if self.key.is_some() {
                    global = global.child("or");
                }
                global = global.child(
                    div()
                        .debug_selector(|| keys_selector("PrtScn"))
                        .child(Keycaps::new(vec![SharedString::new_static("PrtScn")])),
                );
            }
            let any_global = self.key.is_some() || self.print_screen;
            div()
                .flex()
                .items_center()
                .justify_center()
                .gap(px(14.0))
                .h(px(26.0))
                .type_caption()
                .text_color(p.text_secondary)
                .when(any_global, |this| {
                    this.child(global.child(KEYS_ANYWHERE))
                        .child(div().flex_none().w(px(1.0)).h(px(16.0)).bg(p.divider))
                })
                .child(
                    row()
                        .debug_selector(|| NEW_KEY_SELECTOR.into())
                        .child(Keycaps::new(keys_of(NEW_KEY)))
                        .child(KEYS_HERE),
                )
        };

        let words_now = self.stage_words();
        let words_state = window.use_keyed_state("home-stage-words", cx, |_, _| StageWordsStep {
            current: words_now.clone(),
            before: None,
            turns: 0,
        });
        if words_state.read(cx).current != words_now {
            let reduced = cx.reduce_motion();
            words_state.update(cx, |s, _| s.follow(words_now.clone(), reduced));
        }
        let words_step = words_state.read(cx).clone();
        let headline_el = stage_headline(&words_step, &p);
        let keys_el = stage_line(&words_step, rest_keys, &p);

        let secs = self.delay_seconds();
        let bar = self.bar(window, cx);
        // Centred in the stage as tall as the window makes it (the window can be resized);
        // only the bar's coming and going moves the block, so a resize never lags.
        let stage_h = (f32::from(window.viewport_size().height) - TOP_CHROME).max(STAGE_H);
        let centred = (stage_h - BLOCK_H) / 2.0;
        let under: f32 = transition(
            "home-block-under",
            if self.current_bar().is_some() {
                1.0_f32
            } else {
                0.0
            },
            Transition::new(NORMAL).easing(crate::widgets::motion::open()),
            window,
            cx,
        );
        let top = centred + (BLOCK_TOP_UNDER_BAR - centred) * under;
        let countdown = transition(
            "home-countdown",
            if secs > 0 && words_now == StageWords::Rest {
                1.0_f32
            } else {
                0.0
            },
            Transition::new(FADE_IN).easing(decelerate()),
            window,
            cx,
        );
        let shown_secs = crate::widgets::motion::kept(
            &ElementId::from("home-countdown-secs"),
            (secs > 0).then_some(secs),
            window,
            cx,
        );
        // Another delay's line cross-fades with the last (83 ms, decelerate).
        let step = window.use_keyed_state("home-countdown-step", cx, |_, _| CountdownStep {
            secs,
            ..CountdownStep::default()
        });
        if step.read(cx).secs != secs {
            step.update(cx, |step, _| step.follow(secs));
        }
        let step = *step.read(cx);
        let drop_phase = self.drop_phase;
        let drop_layer = (drop_alpha > 0.001).then(|| {
            div()
                .absolute()
                .inset_0()
                .debug_selector(|| DROP_FRAME_SELECTOR.into())
                .child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, (), window, _| {
                            let rect = drop_frame_rect(
                                f32::from(bounds.size.width),
                                f32::from(bounds.size.height),
                                top,
                                drop_expand,
                            );
                            paint_drop_frame(
                                bounds.origin,
                                rect,
                                drop_phase,
                                drop_alpha,
                                &p,
                                window,
                            );
                        },
                    )
                    .size_full(),
                )
        });
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .items_center()
            .pt(px(top))
            .child(
                div()
                    .debug_selector(|| SCENE_SELECTOR.into())
                    .when(scene_alpha < 1.0, |this| this.opacity(scene_alpha))
                    .child(self.scene.clone()),
            )
            .child(headline_el)
            .child(keys_el)
            .child({
                let live_secs = (secs > 0 && words_now == StageWords::Rest).then_some(secs);
                div()
                    .id("home-countdown")
                    .mt(px(10.0))
                    .h(px(16.0))
                    .type_caption()
                    .tnum()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.accent_text)
                    .opacity(countdown)
                    .when_some(live_secs, |this, s| {
                        this.role(Role::Status)
                            .aria_label(format!("New screenshot waits {s} seconds"))
                    })
                    .when_some(shown_secs.filter(|_| countdown > 0.0), |this, secs| {
                        this.child(countdown_line(secs, step))
                    })
                    .a11y_live_if(live_secs.map(|_| gpui::accesskit::Live::Polite))
            })
            .when_some(drop_layer, |this, layer| this.child(layer))
            .when_some(bar, |this, bar| {
                this.child(
                    div()
                        .absolute()
                        .top(px(12.0))
                        .left(px(16.0))
                        .right(px(16.0))
                        .child(bar),
                )
            })
            .into_any_element()
    }

    /// The InfoBar of the moment: Core can't be reached, or the shortcuts are paused (and
    /// sliding away once resumed). It comes down 8 px into place and goes up 8 px as it
    /// leaves, over 167 ms, fading evenly over 83 ms ([`MOVING_FADE`]) both ways; called back
    /// on the way, each turns from where it got to.
    ///
    /// [`MOVING_FADE`]: crate::widgets::motion::MOVING_FADE
    fn bar(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let current = self.current_bar();
        let policy = if current.is_some() {
            Transition::new(FADE_IN).easing(crate::widgets::motion::open())
        } else {
            Transition::new(FADE_IN).easing(crate::widgets::motion::move_curve())
        };
        let shown = transition(
            "home-info-bar",
            if current.is_some() { 1.0_f32 } else { 0.0 },
            policy,
            window,
            cx,
        );
        let faded_in = transition(
            "home-info-bar-fade",
            if current.is_some() { 1.0_f32 } else { 0.0 },
            Transition::new(crate::widgets::motion::MOVING_FADE),
            window,
            cx,
        );
        let content = match (current, self.bar_leaving.clone()) {
            // One bar replaces another in place: the old fades out over the new as the new
            // fades in (83 ms, decelerate).
            (Some(now), Some(before)) => {
                let ease = crate::widgets::motion::decelerate_at;
                let turn = self.bar_turns as usize;
                div()
                    .relative()
                    .child(self.bar_view(now, true, cx).with_animation(
                        ("info-bar-in", turn),
                        Animation::new(crate::widgets::motion::HOVER_FADE).with_easing(ease),
                        |this, t| this.opacity(t),
                    ))
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .right_0()
                            .child(self.bar_view(before, false, cx))
                            .with_animation(
                                ("info-bar-out", turn),
                                Animation::new(crate::widgets::motion::HOVER_FADE)
                                    .with_easing(ease),
                                |this, t| this.opacity(1.0 - t),
                            ),
                    )
                    .into_any_element()
            }
            (Some(now), None) => self.bar_view(now, true, cx).into_any_element(),
            // No bar is due: the last one slides away, taking no input.
            (None, _) if faded_in > 0.0 => self
                .bar_view(self.bar_last.clone()?, false, cx)
                .into_any_element(),
            (None, _) => return None,
        };
        Some(
            div()
                .debug_selector(|| INFO_BAR_SELECTOR.into())
                .when(shown < 1.0 || faded_in < 1.0, |this| {
                    this.opacity(faded_in).top(px(-BAR_SLIDE * (1.0 - shown)))
                })
                .child(content)
                .into_any_element(),
        )
    }

    /// The InfoBar `bar`; `showing` while it is there (tests find it only then, not while it
    /// fades away).
    fn bar_view(&self, bar: Bar, showing: bool, cx: &mut Context<Self>) -> gpui::Div {
        match bar {
            Bar::NotRunning => {
                // Starts Core again; while it starts the words swap to "Starting…" and the
                // button greys (the ask that runs as the window comes forward too).
                let starting = matches!(self.waiting, Some(HomeRequest::Status(_)));
                let retry = PushButton::new("try-again")
                    .label(TRY_AGAIN)
                    .kind(ButtonKind::Standard)
                    .swaps_to_label(STARTING, starting)
                    .disabled(starting)
                    .on_click(cx.listener(|home, _, _, cx| home.try_again(cx)));
                let retry = if showing {
                    retry
                        .focus(&self.bar_focus[0])
                        .test_selector(TRY_AGAIN_SELECTOR)
                } else {
                    retry.inert()
                };
                told(
                    showing,
                    true,
                    PROBLEM_SELECTOR,
                    NOT_RUNNING_TITLE,
                    NOT_RUNNING,
                )
                .child(
                    InfoBar::new(Severity::Critical, NOT_RUNNING)
                        .title(NOT_RUNNING_TITLE)
                        .action(retry),
                )
            }
            Bar::Setup => told(showing, false, SETUP_SELECTOR, SETUP_TITLE, SETUP_MESSAGE).child(
                setup_bar_with_focus(
                    "finish-setup",
                    showing.then_some(FINISH_SETUP_SELECTOR),
                    showing.then_some(&self.bar_focus[0]),
                ),
            ),
            Bar::Paused => {
                let resume = PushButton::new("resume")
                    .label(RESUME)
                    .kind(ButtonKind::Standard)
                    .on_click(cx.listener(|home, e: &ClickEvent, window, cx| {
                        // A double click on Dismiss must not resume shortcuts.
                        if e.click_count() <= 1 {
                            home.set_paused(false, window, cx);
                        }
                    }));
                // The bar that fades away takes no input: it lies over the one that comes.
                let resume = if showing {
                    resume
                        .focus(&self.bar_focus[0])
                        .test_selector(RESUME_SELECTOR)
                } else {
                    resume.inert()
                };
                told(
                    showing,
                    false,
                    PAUSED_SELECTOR,
                    PAUSED_TITLE,
                    PAUSED_MESSAGE,
                )
                .child(
                    InfoBar::new(Severity::Caution, PAUSED_MESSAGE)
                        .title(PAUSED_TITLE)
                        .action(resume),
                )
            }
            Bar::OpenProblem(problem) => {
                let title = problem.title();
                let line = problem.message();
                let assertive = problem.severity() == Severity::Critical;
                let mut bar = InfoBar::new(problem.severity(), div().tnum().child(line.clone()))
                    .title(title.clone());
                if problem.has_open_another() {
                    bar = bar.action(self.bar_button(
                        0,
                        OPEN_ANOTHER,
                        showing,
                        cx,
                        |home, window, cx| home.pick_picture(window, cx),
                    ));
                }
                told(showing, assertive, OPEN_PROBLEM_SELECTOR, &title, &line).child(bar)
            }
            Bar::NotSaved(problem) => {
                let again = self.bar_button(0, TRY_AGAIN, showing, cx, |home, _, cx| {
                    home.save_again(cx);
                });
                told(
                    showing,
                    true,
                    NOT_SAVED_SELECTOR,
                    problem.title,
                    problem.message,
                )
                .child(
                    InfoBar::new(Severity::Critical, problem.message)
                        .title(problem.title)
                        .action(again),
                )
            }
            Bar::Online => {
                let yes = self.bar_button(0, ALLOW, showing, cx, |home, _, cx| {
                    home.answer(true, cx);
                });
                let no = self.bar_button(1, NO_THANKS, showing, cx, |home, _, cx| {
                    home.answer(false, cx);
                });
                told(
                    showing,
                    false,
                    ONLINE_SELECTOR,
                    ONLINE_TITLE,
                    ONLINE_MESSAGE,
                )
                .child(
                    InfoBar::new(Severity::Info, ONLINE_MESSAGE)
                        .title(ONLINE_TITLE)
                        .action(yes)
                        .action(no),
                )
            }
            Bar::Updated => {
                let text = concat!("Facet is now ", env!("CARGO_PKG_VERSION"));
                let dismiss = self.bar_button(0, "Dismiss", showing, cx, |home, _, cx| {
                    home.change(|home| home.installed = false, cx);
                });
                if self.paused == Some(true) {
                    told(showing, false, UPDATE_SELECTOR, PAUSED_TITLE, text).child(
                        InfoBar::new(Severity::Caution, text)
                            .title(PAUSED_TITLE)
                            .action(dismiss),
                    )
                } else {
                    told(showing, false, UPDATE_SELECTOR, text, "")
                        .child(InfoBar::new(Severity::Info, text).action(dismiss))
                }
            }
            Bar::Update(now) => self.update_view(&now, showing, cx),
        }
    }

    /// The bar of a new version, its download and its installation.
    fn update_view(&self, now: &Now, showing: bool, cx: &mut Context<Self>) -> gpui::Div {
        let severity = match now {
            Now::Failed(_) => Severity::Critical,
            _ => Severity::Info,
        };
        let (title, line) = (now.title(), now.line());
        // A download's numbers are its progress line's, which screen readers follow.
        let said = if now.progress().is_some() {
            SharedString::default()
        } else {
            line.clone()
        };
        let mut bar = InfoBar::new(severity, div().tnum().child(line)).title(title.clone());
        if let Now::Available { .. } = now {
            let updates = self.updates.clone();
            bar = bar.link(
                TextLink::new("news", updates::NEWS)
                    .inert(!showing)
                    .test_selector(NEWS_SELECTOR)
                    .on_click(move |_, _, cx| updates.update(cx, |u, cx| u.show_news(cx))),
            );
        }
        if let Some(value) = now.progress() {
            bar = bar.progress(ProgressLine::new("download", title.clone(), value));
        }
        type Act = fn(&mut Updates, &mut Context<Updates>);
        let action: Option<(&'static str, Act)> = match now {
            Now::Available { .. } => Some((DOWNLOAD, Updates::download)),
            Now::Downloading { .. }
            | Now::WaitingForRecording { .. }
            | Now::WaitingForPicture { .. } => Some((updates::CANCEL, Updates::cancel)),
            Now::Ready { .. } => Some((updates::INSTALL, Updates::install)),
            Now::Failed(_) => Some((TRY_AGAIN, Updates::try_again)),
            _ => None,
        };
        if let Some((label, act)) = action {
            bar = bar.action(self.bar_button(0, label, showing, cx, move |home, _, cx| {
                home.updates.update(cx, act);
            }));
        }
        if let Now::Available { .. } | Now::Ready { .. } = now {
            bar = bar.action(self.bar_button(1, NOT_NOW, showing, cx, |home, _, cx| {
                home.not_now(cx);
            }));
        }
        told(
            showing,
            severity == Severity::Critical,
            UPDATE_SELECTOR,
            &title,
            &said,
        )
        .child(bar)
    }

    /// The first (0) or second (1) button of a bar whose buttons change with it.
    fn bar_button(
        &self,
        ix: usize,
        label: &'static str,
        showing: bool,
        cx: &mut Context<Self>,
        act: impl Fn(&mut Home, &mut Window, &mut Context<Home>) + 'static,
    ) -> PushButton {
        let (id, selector) = match ix {
            0 => ("bar-first", BAR_FIRST_SELECTOR),
            _ => ("bar-second", BAR_SECOND_SELECTOR),
        };
        let button = PushButton::new(id)
            .label(label)
            .kind(ButtonKind::Standard)
            .on_click(cx.listener(move |home, e: &ClickEvent, window, cx| {
                // The second click of a double click is for the button that was there first.
                if e.click_count() <= 1 {
                    act(home, window, cx);
                }
            }));
        match self.bar_focus.get(ix) {
            Some(focus) if showing => button.focus(focus).test_selector(selector),
            _ => button.inert(),
        }
    }
}

/// The InfoBar while first run isn't done, with "Finish setup", which opens the Welcome
/// page; Home and Settings show the same. Its button is found by tests as `selector`, and
/// takes no input without one (the bar fading away under another).
pub(crate) fn setup_bar(id: &'static str, selector: Option<&'static str>) -> InfoBar {
    setup_bar_with_focus(id, selector, None)
}

fn setup_bar_with_focus(
    id: &'static str,
    selector: Option<&'static str>,
    focus: Option<&FocusHandle>,
) -> InfoBar {
    let finish = PushButton::new(id)
        .label(FINISH_SETUP)
        .kind(ButtonKind::Standard)
        .on_click(|_, _, cx| crate::app::open_welcome(cx));
    let finish = match (selector, focus) {
        (Some(selector), Some(focus)) => finish.focus(focus).test_selector(selector),
        (Some(selector), None) => finish.test_selector(selector),
        (None, _) => finish.inert(),
    };
    InfoBar::new(Severity::Caution, SETUP_MESSAGE)
        .title(SETUP_TITLE)
        .action(finish)
}

/// Tracks the previous stage headline/subtitle so transitions cross-fade over 83 ms in place.
#[derive(Clone)]
struct StageWordsStep {
    current: StageWords,
    before: Option<StageWords>,
    turns: usize,
}

impl StageWordsStep {
    fn follow(&mut self, next: StageWords, reduced: bool) {
        if self.current != next {
            self.before = (!reduced).then(|| std::mem::replace(&mut self.current, next.clone()));
            self.current = next;
            if !reduced {
                self.turns = self.turns.wrapping_add(1);
            }
        }
    }
}

fn headline_text(words: &StageWords) -> SharedString {
    match words {
        StageWords::Rest => SharedString::new_static(HEADLINE),
        StageWords::Drop => SharedString::new_static(DROP_HEADLINE),
        StageWords::WrongKind => SharedString::new_static(WRONG_DRAG_HEADLINE),
        StageWords::Opening(name) => format!("Opening {name}\u{2026}").into(),
    }
}

fn stage_headline(step: &StageWordsStep, p: &crate::theme::Palette) -> AnyElement {
    let text = headline_text(&step.current);
    let live = (step.current != StageWords::Rest).then_some(gpui::accesskit::Live::Polite);
    let base = div()
        .id("home-headline")
        .role(Role::Heading)
        .aria_level(1)
        .aria_label(text.clone())
        .relative()
        .mt(px(20.0))
        .h(px(28.0))
        .w_full()
        .flex()
        .items_center()
        .justify_center()
        .type_subtitle()
        .text_color(p.text)
        .debug_selector(|| HEADLINE_SELECTOR.into());
    if step.turns == 0 {
        return base.child(text).a11y_live_if(live).into_any_element();
    }
    let ease = crate::widgets::motion::decelerate_at;
    base.child(div().whitespace_nowrap().child(text).with_animation(
        ("home-head-in", step.turns),
        Animation::new(HOVER_FADE).with_easing(ease),
        |this, t| this.opacity(t),
    ))
    .when_some(step.before.as_ref(), |this, prev| {
        this.child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .whitespace_nowrap()
                .child(headline_text(prev))
                .with_animation(
                    ("home-head-out", step.turns),
                    Animation::new(HOVER_FADE).with_easing(ease),
                    |this, t| this.opacity(1.0 - t),
                ),
        )
    })
    .a11y_live_if(live)
    .into_any_element()
}

fn stage_line(
    step: &StageWordsStep,
    rest_keys: impl Fn() -> gpui::Div,
    p: &crate::theme::Palette,
) -> AnyElement {
    let line_for = |words: &StageWords| -> gpui::Div {
        match words {
            StageWords::Rest => rest_keys(),
            StageWords::Drop => div()
                .h(px(26.0))
                .flex()
                .items_center()
                .justify_center()
                .type_caption()
                .text_color(p.text_secondary)
                .whitespace_nowrap()
                .child(DROP_LINE),
            StageWords::WrongKind => div()
                .h(px(26.0))
                .flex()
                .items_center()
                .justify_center()
                .type_caption()
                .text_color(p.text_secondary)
                .whitespace_nowrap()
                .child(WRONG_DRAG_LINE),
            StageWords::Opening(_) => div().h(px(26.0)),
        }
    };
    let base = div()
        .relative()
        .mt(px(12.0))
        .h(px(26.0))
        .w_full()
        .flex()
        .items_center()
        .justify_center()
        .debug_selector(|| STAGE_LINE_SELECTOR.into());
    if step.turns == 0 {
        return base.child(line_for(&step.current)).into_any_element();
    }
    let ease = crate::widgets::motion::decelerate_at;
    base.child(line_for(&step.current).with_animation(
        ("home-line-in", step.turns),
        Animation::new(HOVER_FADE).with_easing(ease),
        |this, t| this.opacity(t),
    ))
    .when_some(step.before.as_ref(), |this, prev| {
        this.child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .child(line_for(prev))
                .with_animation(
                    ("home-line-out", step.turns),
                    Animation::new(HOVER_FADE).with_easing(ease),
                    |this, t| this.opacity(1.0 - t),
                ),
        )
    })
    .into_any_element()
}

/// The countdown line's last changes: the delay it shows, and the one before, for a
/// cross-fade from one delay's line to another's.
#[derive(Clone, Copy, Default)]
struct CountdownStep {
    secs: u8,
    /// The delay shown before the last change between two delays.
    before: u8,
    /// How many such changes there have been.
    turns: usize,
}

impl CountdownStep {
    /// Notes the delay chosen now; a change from one delay to another is a turn.
    fn follow(&mut self, secs: u8) {
        if secs != self.secs {
            if secs > 0 && self.secs > 0 {
                self.before = self.secs;
                self.turns = self.turns.wrapping_add(1);
            }
            self.secs = secs;
        }
    }
}

/// "New screenshot waits `secs` seconds" (only a screenshot waits); after a change from
/// another delay, the old
/// line fades out over the new as the new fades in (83 ms, decelerate).
fn countdown_line(secs: u8, step: CountdownStep) -> AnyElement {
    let line = |secs: u8| SharedString::from(format!("New screenshot waits {secs} seconds"));
    if step.turns == 0 || step.secs != secs {
        return div().child(line(secs)).into_any_element();
    }
    let ease = crate::widgets::motion::decelerate_at;
    div()
        .relative()
        .child(div().child(line(secs)).with_animation(
            ("home-countdown-in", step.turns),
            Animation::new(crate::widgets::motion::HOVER_FADE).with_easing(ease),
            |this, t| this.opacity(t),
        ))
        .child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .whitespace_nowrap()
                .child(line(step.before))
                .with_animation(
                    ("home-countdown-out", step.turns),
                    Animation::new(crate::widgets::motion::HOVER_FADE).with_easing(ease),
                    |this, t| this.opacity(1.0 - t),
                ),
        )
        .into_any_element()
}

/// What New's options offer: the actions that are on, their keys, and whether the keys are
/// paused.
#[derive(Clone)]
struct Offer {
    recording: bool,
    text: bool,
    /// Pin to screen is on: Pin from clipboard is offered.
    pins: bool,
    /// Whether the clipboard holds a picture: Pin from clipboard is enabled.
    clipboard: Rc<dyn Fn() -> bool>,
    keys: Rc<MenuKeys>,
    paused: bool,
}

/// What a row of New's options does.
type Act = fn(&mut Home, &mut Window, &mut Context<Home>);
/// A row of New's options: offered, its label, glyph and test selector, its keys, what it does.
type ActionRow<'a> = (
    bool,
    &'static str,
    &'static str,
    &'static str,
    &'a [String],
    Act,
);

/// The control a capture began from: New's own part (or Ctrl+N), or a row of New's
/// options.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Via {
    New,
    Options,
}

impl Via {
    /// Whether a slow start swaps New's "+ New" to "Starting…": only when New itself was
    /// used. A row of New's options (New recording, Text extractor, New screenshot) has
    /// closed with its menu; New never claims a start it did not begin.
    fn says_starting(self) -> bool {
        self == Via::New
    }
}

/// New's options: New screenshot, New recording (while recording is on), Text extractor
/// (while text recognition is on) and Pin from clipboard (while Pin to screen is on, greyed
/// while the clipboard holds no picture), each with its keys, as the tray menu has them.
fn new_options_entries(home: &WeakEntity<Home>, offer: &Offer) -> Vec<MenuEntry> {
    let rows: [ActionRow<'_>; 3] = [
        (
            true,
            NEW_SCREENSHOT,
            glyph::CAMERA,
            NEW_SCREENSHOT_SELECTOR,
            &offer.keys.screenshot,
            Home::capture_from_options,
        ),
        (
            offer.recording,
            NEW_RECORDING,
            glyph::VIDEO,
            NEW_RECORDING_SELECTOR,
            &offer.keys.record,
            Home::record,
        ),
        (
            offer.text,
            TEXT_EXTRACTOR,
            glyph::FONT,
            TEXT_EXTRACTOR_SELECTOR,
            &offer.keys.text,
            Home::extract_text,
        ),
    ];
    let caps_of = |keys: &[String]| keys.iter().map(|k| SharedString::from(k.clone())).collect();
    let mut entries: Vec<MenuEntry> = rows
        .into_iter()
        .filter(|row| row.0)
        .map(|(_, label, code, selector, keys, act)| {
            let home = home.clone();
            MenuEntry::Item(
                MenuItem::new(SharedString::from(label))
                    .glyph(code)
                    .keys(caps_of(keys), offer.paused)
                    // Each starts a capture: the menu goes at once, as the tray's do.
                    .closes_at_once()
                    .test_selector(selector)
                    .on_select(move |window, cx| {
                        let _ = home.update(cx, |h, cx| act(h, window, cx));
                    }),
            )
        })
        .collect();
    if offer.pins {
        let home = home.clone();
        entries.push(MenuEntry::Item(
            MenuItem::new(PIN_CLIPBOARD)
                .glyph(glyph::PIN)
                .keys(caps_of(&offer.keys.pin_clipboard), offer.paused)
                .disabled(!(offer.clipboard)())
                .test_selector(PIN_CLIPBOARD_SELECTOR)
                .on_select(move |window, cx| {
                    let _ = home.update(cx, |h, cx| h.pin_clipboard(window, cx));
                }),
        ));
    }
    entries.push(MenuEntry::Separator);
    let home = home.clone();
    entries.push(MenuEntry::Item(
        MenuItem::new(OPEN_PICTURE)
            .glyph(glyph::FOLDER_OPEN)
            // In-window shortcut (like Ctrl+N): still works while global shortcuts are paused.
            .keys(keys_of("Ctrl+O"), false)
            .test_selector(OPEN_PICTURE_ROW_SELECTOR)
            .on_select(move |window, cx| {
                let _ = home.update(cx, |h, cx| h.pick_picture(window, cx));
            }),
    ));
    entries
}

impl Render for Home {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.drag_preview && !cx.has_active_drag() && self.drag_over.is_some() {
            self.drag_over = None;
            self.drop_march = None;
            self.scene.update(cx, |sc, cx| sc.set_dragging(false, cx));
        }
        let p = palette(cx);
        self.keep_focus(window, cx);
        let command_bar = self.command_bar(window, cx);
        let stage = self.stage(window, cx);
        let title_bar = (self.own_title_bar && NATIVE_CAPTION)
            .then(|| TitleBar::new("home-title-bar", "Facet").trailing(self.title_more(cx)));
        // Full-bleed Plane-2 `LayerOnMicaBaseAlt` stage sheet below the 32-DIP title bar and
        // 44-DIP Mica Alt command bar, flush left/right/bottom with a 1 px top hairline, matching
        // Windows 11 Snipping Tool.
        let sheet = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .bg(p.layer)
            .border_t_1()
            .border_color(p.layer_stroke)
            .when(!p.high_contrast, |this| {
                this.shadow(vec![
                    BoxShadow::new(px(0.0), px(1.0), p.layer_highlight).inset(),
                ])
            })
            .overflow_hidden()
            .debug_selector(|| SHEET_SELECTOR.into())
            .child(stage);
        div()
            .flex()
            .flex_col()
            .size_full()
            .on_drag_move::<ExternalPaths>(cx.listener(
                |home, e: &DragMoveEvent<ExternalPaths>, _, cx| {
                    let kind = classify_drag(e.drag(cx).paths());
                    home.on_drag_kind(kind, cx);
                },
            ))
            .on_drop::<ExternalPaths>(cx.listener(|home, paths: &ExternalPaths, window, cx| {
                home.on_drop_paths(paths, window, cx);
            }))
            .when(p.high_contrast, |this| this.bg(p.layer))
            .text_color(p.text)
            .when_some(title_bar, |this, bar| this.child(bar))
            .child(command_bar)
            .child(sheet)
            .when(self.own_title_bar, |this| this.child(tip_trail()))
    }
}

/// A bar that says `title` and `line` to screen readers as a live region while it shows.
fn told(
    showing: bool,
    assertive: bool,
    selector: &'static str,
    title: &str,
    line: &str,
) -> gpui::Div {
    let words = format!("{title} {line}");
    let holder = div();
    if !showing {
        return holder;
    }
    let (role, live) = if assertive {
        (Role::Alert, gpui::accesskit::Live::Assertive)
    } else {
        (Role::Status, gpui::accesskit::Live::Polite)
    };
    holder.debug_selector(|| selector.into()).child(
        div()
            .id(selector)
            .role(role)
            .aria_label(words.trim_end().to_owned())
            .absolute()
            .size_full()
            .a11y_live(live),
    )
}

/// Takes the home window out of the picture and sends `request`. Cloaked by `hide`, the
/// window is off the screen one compositor pass later: the request goes then, and the
/// window closes after it (still the foreground window as the request lets Core come
/// forward). When it can't be cloaked it closes first and the request waits [`HIDE_WAIT`]
/// for Windows' closing animation. The program outlives its last window (the application
/// quits only when it has stayed idle), so the send is never cut short.
fn send_once_gone(
    core: Arc<dyn CoreLink>,
    request: Request,
    hide: Arc<dyn Hide>,
    window: &mut Window,
    cx: &mut App,
) {
    let cloaked = hide.cloak(window);
    let handle = window.window_handle();
    if !cloaked {
        window.remove_window();
    }
    cx.spawn(async move |cx| {
        let settled = cloaked
            && cx
                .background_executor()
                .spawn(async move { hide.settle() })
                .await;
        if !settled {
            cx.background_executor().timer(HIDE_WAIT).await;
        }
        let what = format!("{request:?}");
        let sent = cx
            .background_executor()
            .spawn(async move { core.send(request) })
            .await;
        match sent {
            Ok(Reply::Refused { reason }) => warn!("home: Core refused {what}: {reason}"),
            Ok(_) => {}
            Err(e) => warn!("home: {what} not sent: {e:?}"),
        }
        cx.update(|cx| {
            if cloaked {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            }
        });
    })
    .detach();
}

/// Home and Settings share one Core and can replace one another while a
/// command is still on its way. Take a place in line on the UI thread, then
/// wait for earlier commands off it. Reads after a command wait for it too.
#[derive(Clone, Default)]
pub(crate) struct Pauses {
    generation: u64,
    sent: Option<async_channel::Receiver<()>>,
}

impl gpui::Global for Pauses {}

impl Pauses {
    pub(crate) fn current(cx: &App) -> Self {
        cx.try_global::<Self>().cloned().unwrap_or_default()
    }

    pub(crate) fn pending(&self) -> bool {
        self.sent.as_ref().is_some_and(|sent| !sent.is_closed())
    }

    pub(crate) async fn wait(self) {
        if let Some(sent) = self.sent {
            // Dropping the sole sender wakes all readers and the next
            // command, including when Core could not be started.
            let _ = sent.recv().await;
        }
    }

    pub(crate) fn change<T>(
        core: Arc<dyn CoreLink>,
        pause: bool,
        status: fn(&dyn CoreLink) -> Option<T>,
        cx: &mut App,
    ) -> (
        u64,
        impl Future<Output = Option<T>> + Send + 'static + use<T>,
    )
    where
        T: Send + 'static,
    {
        let previous = Self::current(cx);
        let (sent, wait) = async_channel::bounded(1);
        let current = cx.default_global::<Self>();
        current.generation += 1;
        current.sent = Some(wait);
        let command = async move {
            previous.wait().await;
            if !core.start_if_needed() {
                return None;
            }
            let request = if pause {
                Request::Pause
            } else {
                Request::Resume
            };
            match core.send(request) {
                Ok(Reply::Refused { reason }) => warn!("pause refused: {reason}"),
                Ok(_) => {}
                Err(e) => warn!("pause not sent: {e:?}"),
            }
            // A slow status read must not hold up the next command.
            drop(sent);
            status(&*core)
        };
        (current.generation, command)
    }
}

/// Core's state, starting Core first if it does not answer. Blocks: off the UI thread.
pub(crate) fn reach(core: &dyn CoreLink) -> Option<Reply> {
    core.status()
        .or_else(|| core.start_if_needed().then(|| core.status()).flatten())
}

#[cfg(test)]
mod tests {
    use super::Via;

    #[test]
    fn home_keeps_the_action_in_the_tab_order_while_its_bar_shows() {
        use super::Bar;
        for bar in [Bar::NotRunning, Bar::Setup, Bar::Paused, Bar::Updated] {
            assert_eq!(bar.buttons(), 1, "{bar:?}");
        }
        assert_eq!(Bar::Online.buttons(), 2);
    }

    #[test]
    fn home_only_answers_when_the_file_still_says_ask() {
        use super::{Choice, Online, Settings};
        for online in [Online::Ask, Online::On, Online::Off] {
            for yes in [false, true] {
                let mut settings = Settings::default();
                settings.general.online = online;
                Choice::Online(yes).apply(&mut settings);
                let answer = if yes { Online::On } else { Online::Off };
                let expected = if online == Online::Ask {
                    answer
                } else {
                    online
                };
                assert_eq!(settings.general.online, expected);
            }
        }
    }

    #[gpui::test]
    fn updated_home_announces_once_on_the_first_status_and_can_be_dismissed(
        cx: &mut gpui::TestAppContext,
    ) {
        check_update_notice(cx, false);
    }

    #[gpui::test]
    fn paused_shortcuts_do_not_hide_the_new_version(cx: &mut gpui::TestAppContext) {
        check_update_notice(cx, true);
    }

    fn check_update_notice(cx: &mut gpui::TestAppContext, paused: bool) {
        use super::{
            BAR_FIRST_SELECTOR, Bar, Home, RESUME_SELECTOR, SettingsStore, UPDATE_SELECTOR,
        };
        use crate::client::{CoreLink, Tell};
        use snip_ipc::{Always, IpcError, Reply, Request};
        use std::sync::Arc;

        struct Ready(bool);
        impl Tell for Ready {
            fn tell(&self, _: Request) {}
        }
        impl CoreLink for Ready {
            fn send(&self, _: Request) -> Result<Reply, IpcError> {
                Ok(Reply::Status {
                    paused: self.0,
                    first_run_done: true,
                    recording: false,
                    hook_alive: true,
                    version: env!("CARGO_PKG_VERSION").into(),
                    always: Always::Off,
                    failed_shortcuts: vec![],
                    audio: None,
                })
            }
            fn start_if_needed(&self) -> bool {
                false
            }
        }

        cx.update(crate::init_keyboard);
        let mut settings = snip_settings::Settings::default();
        settings.general.online = snip_settings::Online::Off;
        let mut store = SettingsStore::open(None, Box::new(Ready(paused)));
        store.settle(Some(settings), &[]);
        let (home, cx) = cx.add_window_view(move |window, cx| {
            let mut view = Home::new(Arc::new(Ready(paused)), store, |_, _| {}, window, cx)
                .clipboard_with(|| false);
            assert!(!view.installed);
            view.announce_update(cx);
            view
        });
        cx.run_until_parked();
        home.update(cx, |home, _| {
            assert_eq!(home.current_bar(), Some(Bar::Updated));
            assert_eq!(
                home.bar_last,
                Some(Bar::Updated),
                "first status must request a frame"
            );
        });
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
        assert!(cx.debug_bounds(UPDATE_SELECTOR).is_some());
        let position = cx
            .debug_bounds(BAR_FIRST_SELECTOR)
            .expect("Dismiss")
            .center();
        cx.simulate_click(position, gpui::Modifiers::default());
        cx.executor()
            .advance_clock(crate::widgets::motion::HOVER_FADE);
        cx.run_until_parked();
        home.update(cx, |home, cx| {
            home.show_update(cx);
            assert!(!home.installed);
            assert_eq!(home.paused, Some(paused));
            assert_eq!(home.current_bar(), paused.then_some(Bar::Paused));
        });
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
        assert!(cx.debug_bounds(UPDATE_SELECTOR).is_none());
        let resume = cx.debug_bounds(RESUME_SELECTOR);
        assert_eq!(resume.is_some(), paused);
        if let Some(resume) = resume {
            // The second click of a double click lands where Dismiss was.
            assert!(resume.contains(&position));
            let button = gpui::MouseButton::Left;
            cx.simulate_event(gpui::MouseDownEvent {
                position,
                button,
                click_count: 2,
                ..Default::default()
            });
            cx.simulate_event(gpui::MouseUpEvent {
                position,
                button,
                click_count: 2,
                ..Default::default()
            });
            cx.update(|_, cx| assert_eq!(super::Pauses::current(cx).generation, 0));
        }
    }

    /// "Starting…" belongs to New: a capture begun from a row of New's options leaves
    /// "+ New" as it is however slowly Core starts.
    #[test]
    fn only_new_itself_says_starting() {
        assert!(Via::New.says_starting());
        assert!(!Via::Options.says_starting());
    }
}
