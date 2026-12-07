//! The settings window, framed as Windows 11's Settings: the
//! pages in a list on the window's Mica, each with its
//! Segoe Fluent glyph and the accent's sliding indicator pill; the page on a lighter layer
//! with a rounded top-left corner, its title pinned above its cards. Each control is bound to
//! one settings key: a change shows at once and is written straight after, only that key,
//! through the shared writer, off the UI thread ([`crate::client::write_changes`]), changes
//! made meanwhile following in one write; Core is told after each write. The file is read
//! again whenever the window becomes active, so a key Core wrote meanwhile (the last mode,
//! the Text extractor's switches) shows as Core wrote it.
//!
//! Every page is built from [`crate::widgets`]' cards and [`crate::widgets::facet_menu::FacetSelect`]
//! drop-downs. Labels are Snipping Tool's where its settings page has them, else snip's own.

mod about;
mod general;
mod recording;
mod screenshots;
mod shortcuts;
mod text;

use std::cell::OnceCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Animation, AnimationExt as _, AnyElement, App, AppContext as _, BoxShadow, Context, Div,
    ElementId, Entity, FocusHandle, Hsla, InteractiveElement as _, IntoElement, KeyDownEvent,
    MouseButton, ParentElement as _, Pixels, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, px,
};
use gpui_base::{Transition, transition};
use gpui_component::v_flex;
use snip_ipc::{Always, Reply, Request};
use snip_settings::Settings;
use snip_win::RegistryStore;
use tracing::warn;

use crate::Page;
use crate::client::{Change, CoreLink, SettingsStore, unknown_folder, write_changes};
use crate::home::{pause_shortcuts, reach};
use crate::theme::{TypeRamp as _, palette};
use crate::widgets::card::{CARD_GAP, SettingsCard};
use crate::widgets::controls::Toggle;
use crate::widgets::drill::{self, staggered};
use crate::widgets::icon::Tile;
use crate::widgets::info_bar::{InfoBar, Severity};
use crate::widgets::motion::{FAST, Fold, accelerate_at, decelerate_at, kept};
use crate::widgets::nav::{NAV_ITEM_GAP, NavItem, NavPill};
use crate::widgets::scrollbar::ScrollBar;
use crate::widgets::smooth_scroll::SmoothScroll;
use crate::widgets::title_bar::{NATIVE_CAPTION, TitleBar};

pub(crate) use general::{START_AT_SIGN_IN, START_AT_SIGN_IN_DESCRIPTION};
pub use shortcuts::{
    ALWAYS_AFTER_SETUP, KEY_AFTER_SETUP, KeySource, Listening, always_line, always_selector,
    failed_line, failed_selector,
};
pub(crate) use shortcuts::{PRINT_SCREEN_DESCRIPTION, PRINT_SCREEN_TITLE, Which, spaced};

/// Navigation pane width (both expanded inline at `>= NAV_MINIMAL_THRESHOLD` and floating
/// overlay in `LeftMinimal` below `NAV_MINIMAL_THRESHOLD`), matching Windows Settings.
pub const NAV_WIDTH: f32 = 280.0;
/// Window width threshold (in DIPs) below which Settings collapses the inline navigation pane
/// into `LeftMinimal` mode (hamburger button in the title bar opening an overlay nav pane).
pub const NAV_MINIMAL_THRESHOLD: f32 = 860.0;

/// Whether Settings is in `LeftMinimal` mode for a window of `window_width` DIPs.
pub fn is_nav_minimal(window_width: f32) -> bool {
    window_width < NAV_MINIMAL_THRESHOLD
}
/// The width of every drop-down, in DIPs.
const SELECT_WIDTH: f32 = 200.0;
/// Maximum content width of a settings page so switches stay near their labels on wide monitors.
const PAGE_MAX_W: f32 = 1000.0;
/// How long a page takes to settle in when another is chosen, after [`PAGE_IN_DELAY`].
const PAGE_IN: Duration = Duration::from_millis(200);
/// How long the new page waits before it comes in: the page left is then at ~14 %, so the
/// two never show their text at once.
const PAGE_IN_DELAY: Duration = Duration::from_millis(40);
/// How far a page rises as it comes in, in DIPs.
const PAGE_RISE: f32 = 10.0;
/// How long the page left takes to fade out under the new one.
const PAGE_OUT: Duration = Duration::from_millis(90);
/// The page's padding left and right, and the cards' room for their focus rings.
const PAGE_PAD_X: f32 = 36.0;

/// Test lookup (`VisualTestContext::debug_bounds`) of the line that says a change could not
/// be written; recorded only in test builds.
pub const PROBLEM_SELECTOR: &str = "settings-problem";

/// Test lookup of the bar shown while first run isn't done, and of its "Finish setup".
pub const SETUP_SELECTOR: &str = "settings-setup";
/// See [`SETUP_SELECTOR`].
pub const FINISH_SETUP_SELECTOR: &str = "settings-finish-setup";

/// Test lookup of the back button, shown when Settings shares the window with Home.
pub const BACK_SELECTOR: &str = "settings-back";

/// The back button's name and tooltip (WinUI's).
pub const BACK: &str = "Back";

/// What the back button does.
type Back = Rc<dyn Fn(&mut Window, &mut App)>;

/// Test lookup of the line under the page title while the page is scrolled.
pub const PAGE_EDGE_SELECTOR: &str = "settings-page-edge";

/// Test lookup of the navigation's vertical accent selection indicator pill.
pub const NAV_PILL_SELECTOR: &str = "settings-nav-pill";

/// Test lookup of the floating overlay navigation pane in `LeftMinimal` mode.
pub const NAV_OVERLAY_SELECTOR: &str = "settings-nav-overlay";

/// Test lookup of the scrim behind the floating overlay navigation pane.
pub const NAV_SCRIM_SELECTOR: &str = "settings-nav-scrim";

/// Test lookup of the page's vertical overlay scrollbar.
pub const PAGE_SCROLLBAR_SELECTOR: &str = "settings-page-scrollbar";

/// Test lookup of the control bound to `key` (`general.tray_icon`, ...), or of a control
/// with no key (`general.summary.pause`, `about.logs`, ...).
pub fn setting_selector(key: &str) -> String {
    format!("setting-{key}")
}

/// Test lookup of `page` while it is the page shown.
pub fn page_selector(page: Page) -> String {
    format!("settings-page-{}", page.word())
}

/// The pages shown, in order. Recording stays while recording is off: its page holds the
/// switch that turns it back on.
fn shown_pages() -> impl Iterator<Item = Page> {
    [
        Page::General,
        Page::Shortcuts,
        Page::Screenshots,
        Page::Recording,
        Page::Text,
        Page::About,
    ]
    .into_iter()
}

/// A page's title, in the navigation and above its cards.
fn page_title(page: Page) -> &'static str {
    match page {
        Page::General => "General",
        Page::Shortcuts => "Shortcuts",
        Page::Screenshots => "Screenshots",
        Page::Recording => "Recording",
        Page::Text => "Text recognition",
        Page::About => "About",
    }
}

/// `part` of a page (its title, its body) settling in after the `switched`th page change:
/// once the page left is nearly gone ([`PAGE_IN_DELAY`]), [`PAGE_RISE`] up into place on
/// [`open`](crate::widgets::motion::open) over [`PAGE_IN`], opaque within its first 60 %.
/// The first page is simply there, as is a page Settings was entered at (changes up to the
/// `quiet`th): the drill in brings that one in.
fn page_in(part: Div, key: &'static str, switched: usize, quiet: usize) -> AnyElement {
    if switched <= quiet {
        return part.into_any_element();
    }
    part.with_animation(
        (key, switched),
        Animation::new(PAGE_IN_DELAY + PAGE_IN).with_easing(page_in_at),
        |this, t| {
            this.opacity((t / 0.6).min(1.0))
                .top(px(PAGE_RISE * (1.0 - t)))
        },
    )
    .into_any_element()
}

/// How far a page coming in is at `t` of [`PAGE_IN_DELAY`] and [`PAGE_IN`] together: still
/// for the delay, then on [`open`](crate::widgets::motion::open).
fn page_in_at(t: f32) -> f32 {
    let total = (PAGE_IN_DELAY + PAGE_IN).as_secs_f32();
    let x = ((t * total - PAGE_IN_DELAY.as_secs_f32()) / PAGE_IN.as_secs_f32()).clamp(0.0, 1.0);
    crate::widgets::motion::open_at(x)
}

/// The page left when another was chosen: it fades out over [`PAGE_OUT`] (decelerate: most of it at once) under
/// the new one coming in, so the layer is never empty between them.
struct LeavingPage {
    /// Its position in [`shown_pages`].
    ix: usize,
    /// How far it was scrolled.
    scroll_y: Pixels,
    /// When it was left.
    since: Instant,
}

/// A page's title above its cards.
fn title_block(page: Page, cx: &App) -> Div {
    div()
        .relative()
        .flex_none()
        .w_full()
        .max_w(px(PAGE_MAX_W))
        .px(px(PAGE_PAD_X))
        .pt(px(26.0))
        .pb(px(18.0))
        .type_title()
        .text_color(palette(cx).text)
        .child(page_title(page))
}

/// The column of a page's cards.
fn cards_column(body: Vec<AnyElement>) -> Div {
    v_flex()
        .w_full()
        .max_w(px(PAGE_MAX_W))
        .px(px(PAGE_PAD_X))
        .pt(px(4.0))
        .pb(px(28.0))
        .gap(px(CARD_GAP))
        .children(body)
}

/// A page's tile in the navigation.
fn page_tile(page: Page) -> Tile {
    match page {
        Page::General => Tile::General,
        Page::Shortcuts => Tile::Shortcuts,
        Page::Screenshots => Tile::Screenshots,
        Page::Recording => Tile::Recording,
        Page::Text => Tile::Text,
        Page::About => Tile::About,
    }
}

/// Test lookup of `page`'s item in the navigation.
pub fn nav_selector(page: Page) -> String {
    format!("settings-nav-{}", page.word())
}

/// The settings, Core's state and what the pages show besides.
pub(crate) struct Model {
    store: SettingsStore,
    core: Arc<dyn CoreLink>,
    /// Core's shortcuts are paused, as Core last said (or as just asked); `None` until it
    /// answers.
    paused: Option<bool>,
    /// Core has answered at least once since the window opened.
    answered: bool,
    /// Core did not answer the last time it was asked.
    core_down: bool,
    /// First run is done, as Core last said; `None` until it answers.
    setup_done: Option<bool>,
    /// Windows has had a notification from Facet, so lists it in its notification
    /// settings; `None` until read.
    notified: Option<bool>,
    /// Task Manager's Startup apps has Facet turned off; `None` until read off the UI thread.
    startup_off: Option<bool>,
    /// Why the last change could not be written.
    problem: Option<SharedString>,
    /// Changes shown but not yet handed to a write.
    queued: Vec<Change>,
    /// Changes being written now, off the UI thread; `None` while no write runs.
    writing: Option<Vec<Change>>,
    /// The installed text recognition languages; `None` until read (first shown).
    languages: Option<Vec<String>>,
    languages_asked: bool,
    /// The Windows Screenshots folder, read the first time it is shown.
    windows_folder: OnceCell<String>,
    /// The Screen Recordings folder in Videos, read the first time it is shown.
    recordings_folder: OnceCell<String>,
    /// About: why the log folder or the licences could not be opened.
    logs_note: Option<SharedString>,
    licences_note: Option<SharedString>,
    /// About: the version was just copied (its button says so for a moment); counts the
    /// copies, so only the last one's timer puts the button back.
    version_copied: Option<u32>,
    /// "Always use this tool for Win+Shift+S", as Core last said.
    always: Option<Always>,
    /// The shortcuts Core could not register, as Core last said (their text).
    failed: Vec<String>,
    /// Core's keyboard hook is installed and alive (its last status); `None` until asked.
    hook_alive: Option<bool>,
    /// The shortcut being recorded, if any.
    recording: Option<shortcuts::Recording>,
    /// How many recordings have started: each one's id, so keys still on their way from
    /// an earlier one are told apart.
    recordings: u64,
    /// Where the recorder's keys come from.
    key_source: KeySource,
    /// The shortcuts whose keys changed last (their caps drop into place), and how many
    /// changes there have been (each its own animation).
    keys_changed: Vec<shortcuts::Which>,
    keys_changes: u32,
}

impl Model {
    fn new(core: Arc<dyn CoreLink>, store: SettingsStore) -> Model {
        Model {
            store,
            core,
            paused: None,
            answered: false,
            core_down: false,
            setup_done: None,
            notified: None,
            startup_off: None,
            problem: None,
            queued: Vec::new(),
            writing: None,
            languages: None,
            languages_asked: false,
            windows_folder: OnceCell::new(),
            recordings_folder: OnceCell::new(),
            logs_note: None,
            licences_note: None,
            version_copied: None,
            always: None,
            failed: Vec::new(),
            hook_alive: None,
            recording: None,
            recordings: 0,
            key_source: shortcuts::keyboard(),
            keys_changed: Vec::new(),
            keys_changes: 0,
        }
    }

    /// The settings as last read or written.
    pub(crate) fn settings(&self) -> &Settings {
        self.store.get()
    }

    /// Changes the settings with `f`: shown at once (a switch moves on this frame), then
    /// written off the UI thread, only the keys that changed (the file can take a while:
    /// a rename retried, an antivirus scan). Changes made while a write runs follow in the
    /// next. After each write Core is asked for its state, once it has applied the change,
    /// so the keys it could not register and the "always" switch's state show.
    pub(crate) fn set(
        &mut self,
        f: impl Fn(&mut Settings) + Send + Sync + 'static,
        cx: &mut Context<Self>,
    ) {
        let change: Change = Arc::new(f);
        self.store.show(&*change);
        self.queued.push(change);
        self.write_queued(cx);
        cx.notify();
    }

    /// Hands the queued changes to a write, unless one runs (its end starts the next).
    fn write_queued(&mut self, cx: &mut Context<Self>) {
        if self.writing.is_some() || self.queued.is_empty() {
            return;
        }
        let Some(path) = self.store.path() else {
            self.queued.clear();
            self.store.settle(None, &[]);
            self.not_written(&unknown_folder());
            return;
        };
        let batch = std::mem::take(&mut self.queued);
        self.writing = Some(batch.clone());
        let fallback = self.store.saved().clone();
        cx.spawn(async move |model, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { write_changes(&path, &batch, fallback) })
                .await;
            let _ = model.update(cx, |m, cx| m.written(result, cx));
        })
        .detach();
    }

    /// A write ended: the settings show as the file holds them, with the changes still
    /// queued on top.
    fn written(
        &mut self,
        result: Result<(Settings, bool), snip_settings::WriteError>,
        cx: &mut Context<Self>,
    ) {
        self.writing = None;
        match result {
            Ok((settings, wrote)) => {
                self.store.settle(Some(settings), &self.queued);
                self.problem = None;
                if wrote {
                    self.store.tell_changed();
                }
                self.status_after_change(cx);
            }
            Err(e) => {
                self.store.settle(None, &self.queued);
                self.not_written(&e);
            }
        }
        self.write_queued(cx);
        cx.notify();
    }

    fn not_written(&mut self, e: &snip_settings::WriteError) {
        warn!("settings: not written: {e}");
        self.problem = Some(format!("Couldn\u{2019}t save the change: {e}").into());
    }

    /// Tells Core the settings changed and asks its state after, off the UI thread. The
    /// store has told Core already, from a thread of its own; telling again here, before
    /// asking, makes the state the one after the change (Core re-reads the file; a second
    /// read finds nothing new).
    fn status_after_change(&mut self, cx: &mut Context<Self>) {
        let core = Arc::clone(&self.core);
        cx.spawn(async move |model, cx| {
            let status = cx
                .background_executor()
                .spawn(async move {
                    let _ = core.send(Request::SettingsChanged);
                    core.status()
                })
                .await;
            let _ = model.update(cx, |m, cx| m.show_status(status, cx));
        })
        .detach();
    }

    /// Reads the settings file again; the changes still on their way show on top.
    fn reload(&mut self, cx: &mut Context<Self>) {
        let before = self.store.get().clone();
        self.store.reload();
        for change in self.writing.iter().flatten().chain(&self.queued) {
            self.store.show(&**change);
        }
        if *self.store.get() != before {
            cx.notify();
        }
    }

    /// Asks Core's state; `start` starts Core first if it does not answer.
    fn ask_status(&mut self, start: bool, cx: &mut Context<Self>) {
        let core = Arc::clone(&self.core);
        cx.spawn(async move |model, cx| {
            let status = cx
                .background_executor()
                .spawn(async move { if start { reach(&*core) } else { core.status() } })
                .await;
            let _ = model.update(cx, |m, cx| m.show_status(status, cx));
        })
        .detach();
    }

    fn show_status(&mut self, status: Option<Reply>, cx: &mut Context<Self>) {
        let (hook_alive, paused, answered, core_down, setup_done, always, failed) = match status {
            Some(Reply::Status {
                paused,
                always,
                failed_shortcuts,
                first_run_done,
                hook_alive,
                ..
            }) => (
                Some(hook_alive),
                Some(paused),
                true,
                false,
                Some(first_run_done),
                Some(always),
                failed_shortcuts,
            ),
            _ => (
                self.hook_alive,
                None,
                self.answered,
                true,
                None,
                None,
                Vec::new(),
            ),
        };
        if self.hook_alive == hook_alive
            && self.paused == paused
            && self.answered == answered
            && self.core_down == core_down
            && self.setup_done == setup_done
            && self.always == always
            && self.failed == failed
        {
            return;
        }
        self.hook_alive = hook_alive;
        self.paused = paused;
        self.answered = answered;
        self.core_down = core_down;
        self.setup_done = setup_done;
        self.always = always;
        self.failed = failed;
        cx.notify();
    }

    /// The pause switch: shows the new state at once, sends `Pause` or `Resume`, then shows
    /// the state Core reports.
    fn set_paused(&mut self, pause: bool, cx: &mut Context<Self>) {
        self.paused = Some(pause);
        cx.notify();
        let core = Arc::clone(&self.core);
        cx.spawn(async move |model, cx| {
            let status = cx
                .background_executor()
                .spawn(async move { pause_shortcuts(&*core, pause) })
                .await;
            let _ = model.update(cx, |m, cx| m.show_status(status, cx));
        })
        .detach();
    }

    /// Reads off the UI thread whether Windows has had a notification from Facet and whether
    /// Task Manager's Startup apps has disabled Facet's Run entry.
    fn check_notified(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |model, cx| {
            let (notified, startup_off) = cx
                .background_executor()
                .spawn(async move {
                    (
                        snip_win::windows_records::has_notified(&RegistryStore),
                        snip_win::windows_records::startup_off_in_windows(),
                    )
                })
                .await;
            let _ = model.update(cx, |m, cx| {
                if m.notified != Some(notified) || m.startup_off != Some(startup_off) {
                    m.notified = Some(notified);
                    m.startup_off = Some(startup_off);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Opens Windows' Notifications page, where priority notifications are set. Windows
    /// lists Facet there only once it has had a notification from it: until then Core is
    /// asked for one first, and the page opens once Windows has taken it (or after
    /// [`NOTIFIED_WAIT`]). Off the UI thread.
    pub(crate) fn open_priority_settings(&mut self, cx: &mut Context<Self>) {
        let core = Arc::clone(&self.core);
        cx.spawn(async move |model, cx| {
            let notified = cx
                .background_executor()
                .spawn(async move {
                    let store = RegistryStore;
                    if !snip_win::windows_records::has_notified(&store) {
                        match core.send(Request::FirstNotification) {
                            Ok(Reply::Ok) => wait_until_notified(&store),
                            Ok(other) => warn!("settings: no first notification: {other:?}"),
                            Err(e) => warn!("settings: no first notification: {e:?}"),
                        }
                    }
                    if let Err(e) = snip_win::open_address(general::NOTIFICATION_SETTINGS) {
                        warn!("settings: cannot open Windows' notification settings: {e}");
                    }
                    snip_win::windows_records::has_notified(&store)
                })
                .await;
            let _ = model.update(cx, |m, cx| {
                m.notified = Some(notified);
                cx.notify();
            });
        })
        .detach();
    }

    /// Reads the installed recognition languages off the UI thread, once.
    fn load_languages(&mut self, cx: &mut Context<Self>) {
        if self.languages_asked {
            return;
        }
        self.languages_asked = true;
        cx.spawn(async move |model, cx| {
            let list = cx
                .background_executor()
                .spawn(async move { snip_ocr::languages() })
                .await;
            let _ = model.update(cx, |m, cx| {
                m.languages = Some(list);
                cx.notify();
            });
        })
        .detach();
    }

    /// The Windows Screenshots folder, for the folder row while `folder` is empty.
    fn windows_folder(&self) -> &str {
        self.windows_folder.get_or_init(|| {
            snip_win::screenshots_folder()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|e| {
                    warn!("settings: no Screenshots folder: {e}");
                    // Snipping Tool's own words for it (`SettingTitle_AutoSaveScreenshotsSub`).
                    "Pictures > Screenshots".to_owned()
                })
        })
    }

    /// The Screen Recordings folder in Videos, for the folder row while `recording.folder`
    /// is empty. Only where it is: the folder is made by the first save, never here.
    fn recordings_folder(&self) -> &str {
        self.recordings_folder.get_or_init(|| {
            snip_win::recordings_path("")
                .map(|p| p.display().to_string())
                .unwrap_or_else(|e| {
                    warn!("settings: no Screen Recordings folder: {e}");
                    // Snipping Tool's folder name (`AutoSaveRecordingsLocation`) in Videos.
                    "Videos > Screen Recordings".to_owned()
                })
        })
    }
}

/// How long the priority notifications button waits for Windows to list Facet after its
/// first notification, before it opens Windows' page anyway.
const NOTIFIED_WAIT: Duration = Duration::from_millis(1500);

/// Waits until Windows lists Facet in its notification settings, at most
/// [`NOTIFIED_WAIT`]. Blocks: off the UI thread.
fn wait_until_notified(store: &RegistryStore) {
    let end = Instant::now() + NOTIFIED_WAIT;
    while !snip_win::windows_records::has_notified(store) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The settings window's content.
pub struct SettingsWindow {
    model: Entity<Model>,
    /// The position of the page shown, in [`shown_pages`].
    page_ix: usize,
    /// How many times another page was chosen: the page comes in with a short entrance
    /// each time, never at the window's opening (it must not wait).
    page_switches: usize,
    /// The page left, while it fades out.
    leaving: Option<LeavingPage>,
    /// The page's scroll, to draw the line under the title while it is scrolled.
    page_scroll: ScrollHandle,
    /// The navigation's items, for the keyboard (the arrows move between them).
    nav_focus: Vec<FocusHandle>,
    /// The back button's action, when Settings shares the window with Home.
    back: Option<Back>,
    /// Whether the floating overlay navigation pane is open in `LeftMinimal` mode.
    pane_open: bool,
    /// Overlay navigation pane slide-in/slide-out state (`Some((since, opening))`).
    pane_anim: Option<(Instant, bool)>,
    /// Whether `SettingsWindow` renders its own integrated 48-DIP TitleBar (standalone mode);
    /// `MainWindow` sets this to `false` because `MainWindow` hosts the fixed TitleBar above
    /// the drill-in content box.
    own_title_bar: bool,
    /// Target width override while `MainWindow` glides from Home's narrow size to Settings'
    /// wide size, preventing a transient `LeftMinimal` flash during drill-in.
    min_width_override: Option<f32>,
    /// The drill in under way: when it began, and the page change it showed (its page's
    /// rows rise in only while that page shows).
    drilled: Option<(Instant, usize)>,
    /// Page changes up to this one came while Settings was not shown: their page comes in
    /// with the drill in, not with a page entrance of its own.
    quiet_switches: usize,
    _subscriptions: Vec<Subscription>,
}

impl SettingsWindow {
    /// The window's content, at `page` (General if `None`), with the settings in `store`.
    /// It asks Core's state at once, starting Core if it does not answer.
    pub fn new(
        core: Arc<dyn CoreLink>,
        store: SettingsStore,
        page: Option<Page>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SettingsWindow {
        let model = cx.new(|_| Model::new(core, store));
        let observe = cx.observe_in(&model, window, |_, _, _, cx| {
            cx.notify();
        });
        let activation = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.model.update(cx, |m, cx| {
                    m.reload(cx);
                    m.ask_status(false, cx);
                    m.check_notified(cx);
                });
            } else {
                // The recorder takes the whole keyboard: never while the user is elsewhere.
                this.model.update(cx, |m, cx| m.stop_recording(cx));
            }
        });
        model.update(cx, |m, cx| {
            m.ask_status(true, cx);
            m.check_notified(cx);
        });
        SettingsWindow {
            model,
            page_ix: page_index(page),
            page_switches: 0,
            leaving: None,
            page_scroll: ScrollHandle::new(),
            nav_focus: shown_pages().map(|_| cx.focus_handle()).collect(),
            back: None,
            pane_open: false,
            pane_anim: None,
            own_title_bar: true,
            min_width_override: None,
            drilled: None,
            quiet_switches: 0,
            _subscriptions: vec![observe, activation],
        }
    }

    /// Takes the recorder's keys from `source` instead of the keyboard: for tests, which must
    /// never take the user's keyboard.
    pub fn set_key_source(&mut self, source: KeySource, cx: &mut Context<Self>) {
        self.model.update(cx, |m, _| m.key_source = source);
    }

    /// Shows a back button in the title bar that does `back` (Settings in Home's window).
    pub fn on_back(&mut self, back: impl Fn(&mut Window, &mut App) + 'static) {
        self.back = Some(Rc::new(back));
    }

    /// Tells Settings that an enclosing window (`MainWindow`) owns the fixed TitleBar.
    pub(crate) fn set_own_title_bar(&mut self, own: bool) {
        self.own_title_bar = own;
    }

    /// Supplies the target window width while `MainWindow` glides to Settings' width, or
    /// `None` once the glide completes.
    pub(crate) fn set_min_width_override(&mut self, width: Option<f32>) {
        self.min_width_override = width;
    }

    /// Whether the floating `LeftMinimal` navigation pane is open.
    pub fn is_pane_open(&self) -> bool {
        self.pane_open
    }

    /// Toggles the floating `LeftMinimal` navigation pane.
    pub fn toggle_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pane_open {
            self.close_pane(cx);
        } else {
            self.open_pane(window, cx);
        }
    }

    /// Opens the floating `LeftMinimal` navigation pane (167 ms decelerate slide-in).
    pub fn open_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pane_open {
            return;
        }
        self.pane_open = true;
        self.pane_anim = (!cx.reduce_motion()).then(|| (cx.background_executor().now(), true));
        self.focus_nav(window, cx);
        cx.notify();
    }

    /// Closes the floating `LeftMinimal` navigation pane (167 ms accelerate slide-out).
    pub fn close_pane(&mut self, cx: &mut Context<Self>) {
        if !self.pane_open {
            return;
        }
        self.pane_open = false;
        self.pane_anim = (!cx.reduce_motion()).then(|| (cx.background_executor().now(), false));
        cx.notify();
    }

    /// The window turned to this view again: the settings file and Core's state are read
    /// again, as on the window's activation, and the focus goes to the page's item.
    pub(crate) fn entered(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pane_open = false;
        self.pane_anim = None;
        self.model.update(cx, |m, cx| {
            m.reload(cx);
            m.ask_status(false, cx);
            m.check_notified(cx);
        });
        if !is_nav_minimal(f32::from(window.viewport_size().width)) {
            self.focus_nav(window, cx);
        }
    }

    /// The window turned to this view: its page shows without a page entrance of its own
    /// (none fades out under it), and with `since` (animations on), the navigation and the
    /// page's rows rise into place one after the other as Settings drills in.
    pub(crate) fn drill_in(&mut self, since: Option<Instant>, cx: &mut Context<Self>) {
        self.quiet_switches = self.page_switches;
        self.leaving = None;
        self.drilled = since.map(|at| (at, self.page_switches));
        cx.notify();
    }

    /// The drill in's rows are still rising into place.
    pub fn staggering(&self) -> bool {
        self.drilled.is_some()
    }

    /// Puts the keyboard focus on the navigation's item of the page shown.
    pub(crate) fn focus_nav(&self, window: &mut Window, cx: &mut App) {
        if let Some(focus) = self.nav_focus.get(self.page_ix) {
            window.focus(focus, cx);
        }
    }

    /// The window turns away from this view: a shortcut being recorded stops and any open
    /// overlay navigation pane closes.
    pub(crate) fn left(&mut self, cx: &mut Context<Self>) {
        self.pane_open = false;
        self.pane_anim = None;
        self.model.update(cx, |m, cx| m.stop_recording(cx));
    }

    /// A shortcut is being recorded (the recorder has the keyboard, Esc included).
    pub(crate) fn recording(&self, cx: &App) -> bool {
        self.model.read(cx).recording.is_some()
    }

    /// Shows `page`.
    pub fn show_page(&mut self, page: Page, cx: &mut Context<Self>) {
        self.choose(page_index(Some(page)), cx);
    }

    /// Shows the page at `ix` in the list, closing the `LeftMinimal` overlay pane if open.
    fn choose(&mut self, ix: usize, cx: &mut Context<Self>) {
        if self.pane_open {
            self.close_pane(cx);
        }
        if ix != self.page_ix {
            self.leaving = (!cx.reduce_motion()).then(|| LeavingPage {
                ix: self.page_ix,
                scroll_y: self.page_scroll.offset().y,
                since: cx.background_executor().now(),
            });
            self.page_ix = ix;
            self.page_switches += 1;
            // Each page opens at its top.
            self.page_scroll.set_offset(gpui::point(px(0.0), px(0.0)));
            // A shortcut being recorded belongs to the page left (an open menu goes with it).
            self.model.update(cx, |m, cx| m.stop_recording(cx));
        }
        cx.notify();
    }

    /// The arrows in the navigation: the next or previous page, chosen and focused, as in
    /// Windows' Settings. Esc dismisses an open `LeftMinimal` overlay pane.
    fn on_nav_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.pane_open && event.keystroke.key == "escape" {
            cx.stop_propagation();
            self.close_pane(cx);
            return;
        }
        let count = self.nav_focus.len();
        let Some(at) = self.nav_focus.iter().position(|f| f.is_focused(window)) else {
            return;
        };
        let to = match event.keystroke.key.as_str() {
            "down" => (at + 1).min(count.saturating_sub(1)),
            "up" => at.saturating_sub(1),
            "home" => 0,
            "end" => count.saturating_sub(1),
            _ => return,
        };
        cx.stop_propagation();
        if let Some(focus) = self.nav_focus.get(to) {
            window.focus(focus, cx);
        }
        self.choose(to, cx);
    }

    /// The cards of `page`, under its title.
    fn body(&self, page: Page, cx: &App) -> Vec<AnyElement> {
        match page {
            Page::General => general::page(&self.model, cx),
            Page::Shortcuts => shortcuts::page(&self.model, cx),
            Page::Screenshots => screenshots::page(&self.model, cx),
            Page::Recording => recording::page(&self.model, cx),
            Page::Text => text::page(&self.model, cx),
            Page::About => about::page(&self.model, cx),
        }
    }

    /// The page left, `opacity` strong, where it was: drawn under the new page and deaf to
    /// the pointer.
    fn leaving_page(&self, leaving: &LeavingPage, opacity: f32, cx: &App) -> AnyElement {
        let page = shown_pages().nth(leaving.ix).unwrap_or(Page::General);
        v_flex()
            .id(("settings-page-leaving", leaving.ix))
            .absolute()
            .inset_0()
            .overflow_hidden()
            .opacity(opacity)
            .child(title_block(page, cx))
            .child(
                div().flex_1().min_h_0().w_full().overflow_hidden().child(
                    cards_column(self.body(page, cx))
                        .relative()
                        .top(leaving.scroll_y),
                ),
            )
            .child(div().absolute().inset_0().occlude())
            .into_any_element()
    }

    /// The navigation list items and two-phase accent pill; shared by both the expanded inline
    /// pane and the `LeftMinimal` floating overlay pane.
    fn nav_list(
        &self,
        since: Option<Duration>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let items: Vec<AnyElement> = shown_pages()
            .enumerate()
            .map(|(ix, page)| {
                let item = NavItem::new(
                    ("nav", ix),
                    page_tile(page),
                    page_title(page),
                    &self.nav_focus[ix],
                )
                .selected(ix == self.page_ix)
                .prefixed_selector("settings-nav-", page.word())
                .on_click(cx.listener(move |this, _, _, cx| this.choose(ix, cx)));
                staggered(item, ix + 1, since)
            })
            .collect();
        // The accent pill rises with its item during drill-in.
        let pill = match since {
            None => NavPill::new(self.page_ix)
                .test_selector(NAV_PILL_SELECTOR)
                .into_any_element(),
            Some(since) => {
                let (opacity, rise) = drill::stagger(self.page_ix + 1, since);
                div()
                    .absolute()
                    .left_0()
                    .top(px(rise))
                    .opacity(opacity)
                    .child(NavPill::new(self.page_ix).test_selector(NAV_PILL_SELECTOR))
                    .into_any_element()
            }
        };
        div()
            .id("settings-nav-list")
            .relative()
            .flex()
            .flex_col()
            .gap(px(NAV_ITEM_GAP))
            .children(items)
            .child(pill)
    }

    /// Expanded inline navigation pane on the Mica (`>= 860` DIPs).
    fn nav(&self, since: Option<Duration>, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        v_flex()
            .id("settings-nav")
            .flex_none()
            .w(px(NAV_WIDTH))
            .h_full()
            .pt(px(2.0))
            .px(px(4.0))
            .on_key_down(cx.listener(Self::on_nav_key))
            .child(self.nav_list(since, cx))
    }

    /// Floating `LeftMinimal` overlay navigation pane (`< 860` DIPs): `280` px wide, `p.fly`
    /// surface with 8 px right corners, 1 px `p.flyout_stroke` border, flyout shadow, 167 ms
    /// decelerate slide-in / 167 ms accelerate slide-out, dismissed by scrim click, Esc, or pick.
    fn overlay_nav(
        &mut self,
        now: Instant,
        reduced: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let progress = match self.pane_anim {
            Some((since, opening)) if !reduced => {
                let raw = (now.saturating_duration_since(since).as_secs_f32() / FAST.as_secs_f32())
                    .clamp(0.0, 1.0);
                if raw >= 1.0 {
                    self.pane_anim = None;
                    if opening { 1.0 } else { 0.0 }
                } else {
                    window.request_animation_frame();
                    if opening {
                        decelerate_at(raw)
                    } else {
                        1.0 - accelerate_at(raw)
                    }
                }
            }
            _ => {
                self.pane_anim = None;
                if self.pane_open { 1.0 } else { 0.0 }
            }
        };
        if !self.pane_open && progress <= 0.001 {
            return None;
        }
        let p = palette(cx);
        let [far, near] = p.fly_shadow;
        let shadows = if p.high_contrast {
            Vec::new()
        } else {
            vec![
                BoxShadow::new(px(4.0), px(0.0), Hsla::black().opacity(far * progress))
                    .blur_radius(px(16.0)),
                BoxShadow::new(px(1.0), px(0.0), Hsla::black().opacity(near * progress))
                    .blur_radius(px(4.0)),
            ]
        };
        let slide_x = -NAV_WIDTH * (1.0 - progress);
        let scrim_alpha = if p.high_contrast {
            0.0
        } else {
            0.22 * progress
        };
        Some(
            div()
                .id("settings-nav-overlay-root")
                .absolute()
                .inset_0()
                .on_key_down(cx.listener(Self::on_nav_key))
                .child(
                    div()
                        .id("settings-nav-scrim")
                        .absolute()
                        .inset_0()
                        .bg(Hsla::black().opacity(scrim_alpha))
                        .when(self.pane_open, |this| {
                            this.occlude()
                                .debug_selector(|| NAV_SCRIM_SELECTOR.into())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.close_pane(cx);
                                    }),
                                )
                        }),
                )
                .child(
                    v_flex()
                        .id("settings-nav-overlay-pane")
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(px(slide_x))
                        .w(px(NAV_WIDTH))
                        .pt(px(6.0))
                        .px(px(4.0))
                        .bg(p.fly)
                        .rounded_r(px(crate::theme::RADIUS_SURFACE))
                        .border_t_1()
                        .border_r_1()
                        .border_b_1()
                        .border_color(p.flyout_stroke)
                        .shadow(shadows)
                        .occlude()
                        .when(self.pane_open, |this| {
                            this.debug_selector(|| NAV_OVERLAY_SELECTOR.into())
                        })
                        .child(self.nav_list(None, cx)),
                )
                .into_any_element(),
        )
    }
}

/// The position of `page` in the list; 0 (General) for none.
fn page_index(page: Option<Page>) -> usize {
    page.and_then(|p| shown_pages().position(|s| s == p))
        .unwrap_or(0)
}

impl Render for SettingsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = shown_pages().nth(self.page_ix).unwrap_or(Page::General);
        // The recognition languages are read the first time their page shows, off the UI
        // thread.
        if page == Page::Text && !self.model.read(cx).languages_asked {
            let model = self.model.clone();
            cx.defer(move |cx| model.update(cx, |m, cx| m.load_languages(cx)));
        }
        // The drill in's stagger, while it runs; the page's rows take part only while the
        // page it showed is still the one shown.
        let now = cx.background_executor().now();
        let reduced = cx.reduce_motion();
        let since = (!reduced)
            .then(|| {
                self.drilled.and_then(|(at, _)| {
                    let since = now.saturating_duration_since(at);
                    (since < drill::stagger_end()).then_some(since)
                })
            })
            .flatten();
        if since.is_some() {
            window.request_animation_frame();
        } else {
            self.drilled = None;
        }
        let rows_since = since.filter(|_| {
            self.drilled
                .is_some_and(|(_, switched)| switched == self.page_switches)
        });
        let body: Vec<AnyElement> = self
            .body(page, cx)
            .into_iter()
            .enumerate()
            .map(|(ix, card)| staggered(card, ix + 1, rows_since))
            .collect();
        let setup_due = self.model.read(cx).setup_done == Some(false);
        let problem = self.model.read(cx).problem.clone();
        let showing = problem.is_some();
        // The bar keeps its words while it folds away.
        let problem = kept(&ElementId::from("settings-problem"), problem, window, cx);
        let p = palette(cx);
        let viewport_w = f32::from(window.viewport_size().width);
        let minimal = is_nav_minimal(self.min_width_override.unwrap_or(viewport_w));
        if !minimal && (self.pane_open || self.pane_anim.is_some()) {
            self.pane_open = false;
            self.pane_anim = None;
        }
        let inline_nav = (!minimal).then(|| self.nav(since, cx));
        let overlay_nav = if minimal {
            self.overlay_nav(now, reduced, window, cx)
        } else {
            None
        };
        let content = SmoothScroll::new(
            ("settings-page-scroll", self.page_ix),
            &self.page_scroll,
            div()
                .id(("settings-page", self.page_ix))
                .size_full()
                .track_scroll(&self.page_scroll)
                .child(cards_column(body))
                .overflow_y_scroll(),
        );
        // Content scrolled up under the title stops at a clean line: a hairline fades in
        // along the top of the page's scrolling area (83 ms), as WinUI's scrolled headers.
        // Only content really scrolled away from the top counts: a page too short to scroll
        // may still take a wheel's offset, which its layout then ignores.
        let reach = self.page_scroll.max_offset().y;
        let scrolled = reach > px(0.5) && self.page_scroll.offset().y.max(-reach) < px(-0.5);
        let edge: f32 = transition(
            ElementId::from("settings-page-edge"),
            if scrolled { 1.0_f32 } else { 0.0 },
            Transition::new(crate::widgets::motion::HOVER_FADE)
                .easing(crate::widgets::motion::decelerate()),
            window,
            cx,
        );
        let switched = self.page_switches;
        let page_area = div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(content)
            .child(
                ScrollBar::vertical("settings-page-scrollbar", &self.page_scroll)
                    .reset_key(self.page_switches)
                    .test_selector(PAGE_SCROLLBAR_SELECTOR),
            )
            .when(edge > 0.0 || scrolled, |this| {
                this.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .w_full()
                        .max_w(px(PAGE_MAX_W))
                        .px(px(PAGE_PAD_X))
                        .when(scrolled, |this| {
                            this.debug_selector(|| PAGE_EDGE_SELECTOR.into())
                        })
                        .child(div().h(px(1.0)).bg(p.divider.opacity(edge))),
                )
            });
        // A new page settles in: once the page left has nearly faded (90 ms), its title and
        // body rise 10 DIPs as they fade in, together (40 ms in, 200 ms).
        let quiet = self.quiet_switches;
        let page_area = page_in(page_area, "page-in", switched, quiet);
        let out = (!reduced)
            .then(|| {
                self.leaving.as_ref().and_then(|l| {
                    let t = now.saturating_duration_since(l.since).as_secs_f32()
                        / PAGE_OUT.as_secs_f32();
                    (t < 1.0).then(|| 1.0 - crate::widgets::motion::decelerate_at(t))
                })
            })
            .flatten();
        let leaving = match (out, &self.leaving) {
            (Some(opacity), Some(l)) => {
                window.request_animation_frame();
                Some(self.leaving_page(l, opacity, cx))
            }
            _ => {
                self.leaving = None;
                None
            }
        };
        // The page on its layer: lighter than the Mica; in LeftMinimal (no inline pane),
        // spans full width with only a top border (`NavigationViewMinimalContentGridBorderThickness`).
        let layer = v_flex()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(p.layer)
            .border_t_1()
            .when(!minimal, |this| {
                this.border_l_1()
                    .rounded_tl(px(crate::theme::RADIUS_SURFACE))
            })
            .border_color(p.layer_stroke)
            .overflow_hidden()
            .children(leaving)
            // While first run isn't done, Home's bar, unfolding above the page's title and
            // folding away once "Done" has been pressed.
            .child(Fold::new(
                "settings-setup",
                setup_due,
                Some(
                    div()
                        .when(setup_due, |this| {
                            this.debug_selector(|| SETUP_SELECTOR.into())
                        })
                        .w_full()
                        .max_w(px(PAGE_MAX_W))
                        .px(px(PAGE_PAD_X))
                        .pt(px(16.0))
                        .child(crate::home::setup_bar(
                            "settings-finish-setup",
                            setup_due.then_some(FINISH_SETUP_SELECTOR),
                        ))
                        .into_any_element(),
                ),
            ))
            .child(staggered(
                page_in(
                    title_block(page, cx).debug_selector(move || page_selector(page)),
                    "page-title-in",
                    switched,
                    quiet,
                ),
                0,
                rows_since,
            ))
            .child(page_area)
            .child(Fold::new(
                "settings-problem",
                showing,
                problem.map(|problem| {
                    div()
                        .when(showing, |this| {
                            this.debug_selector(|| PROBLEM_SELECTOR.into())
                        })
                        .px(px(PAGE_PAD_X))
                        .pt(px(8.0))
                        .pb(px(12.0))
                        .child(InfoBar::new(Severity::Critical, problem))
                        .into_any_element()
                }),
            ));
        let title_bar = (self.own_title_bar && NATIVE_CAPTION).then(|| {
            let mut bar = TitleBar::new("settings-title-bar", "Settings");
            if let Some(back) = self.back.clone() {
                bar = bar.back(BACK, BACK_SELECTOR, move |_, window, cx| back(window, cx));
            }
            if minimal {
                bar = bar.hamburger(cx.listener(|this, _, window, cx| {
                    this.toggle_pane(window, cx);
                }));
            }
            bar
        });
        let main_row = div()
            .relative()
            .flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .children(inline_nav)
            .child(layer)
            .when_some(overlay_nav, |this, nav| this.child(nav));
        div()
            .flex()
            .flex_col()
            .size_full()
            .when(p.high_contrast, |this| this.bg(p.layer))
            .text_color(p.text)
            .when_some(title_bar, |this, bar| this.child(bar))
            .child(main_row)
            .when(self.own_title_bar, |this| {
                this.child(crate::widgets::tooltip::tip_trail())
            })
    }
}

/// Opens `address` (a page of Windows' Settings) off the UI thread: ShellExecute waits
/// while Settings starts. `what` names it in the log when it fails.
pub(crate) fn open_off_thread(address: &'static str, what: &'static str, cx: &App) {
    cx.background_executor()
        .spawn(async move {
            if let Err(e) = snip_win::open_address(address) {
                warn!("settings: cannot open {what}: {e}");
            }
        })
        .detach();
}

/// A card whose switch is bound to one setting.
pub(crate) fn switch_card(
    model: &Entity<Model>,
    key: &'static str,
    title: &'static str,
    get: fn(&Settings) -> bool,
    set: fn(&mut Settings, bool),
    disabled: bool,
    cx: &App,
) -> SettingsCard {
    let on = get(model.read(cx).settings());
    let model = model.clone();
    SettingsCard::new(key, title)
        .disabled(disabled)
        .child(switch(key, title, on, disabled, move |v, cx| {
            model.update(cx, |m, cx| m.set(move |s| set(s, v), cx));
        }))
}

/// A switch with "On" or "Off" before it, as Windows' Settings shows them; found by tests
/// under [`setting_selector`] of `key`.
pub(crate) fn switch(
    key: &'static str,
    title: &'static str,
    on: bool,
    disabled: bool,
    changed: impl Fn(bool, &mut App) + 'static,
) -> Toggle {
    Toggle::new(key, title)
        .checked(on)
        .disabled(disabled)
        .setting_selector(key)
        .on_change(move |v, _, cx| changed(v, cx))
}
