//! The settings window, framed as Windows 11's Settings: the
//! pages in a list on the window's Mica, each with its
//! Segoe Fluent glyph and the accent's sliding indicator pill; the page on a lighter layer
//! with a rounded top-left corner, its title pinned above its cards. Each control is bound to
//! one settings key. A change shows at once. The worker sends audio clicks to Core
//! and writes other changes to the file, batching edits made while it works.
//! The file is read again whenever the window becomes active, so a key Core wrote meanwhile (the last mode,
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

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, BoxShadow, Context, Div, ElementId, Entity, FocusHandle,
    InteractiveElement as _, IntoElement, KeyDownEvent, Orientation, ParentElement as _, Pixels,
    Render, Role, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Window, div, px,
};
use snip_ipc::{Always, RecordingAudio, Reply, Request};
use snip_settings::{Online, Settings, Shortcut};
use snip_win::RegistryStore;
use tracing::warn;

use crate::Page;
use crate::client::{
    Change, CoreLink, SettingsStatus, SettingsStore, audio_changes, unknown_folder, write_changes,
};
use crate::home::Pauses;
use crate::theme::{TypeRamp as _, palette};
use crate::updates;
use crate::widgets::card::{CARD_GAP, SettingsCard};
use crate::widgets::controls::{PushButton, Toggle};
use crate::widgets::drill::{self, Pose, Turn, lowered};
use crate::widgets::icon::Tile;
use crate::widgets::info_bar::{Problem, settings_not_written};
use crate::widgets::motion::{Fold, Transition, kept, transition};
use crate::widgets::nav::{NAV_ITEM_GAP, NavItem, NavPill, NavSelection};
use crate::widgets::scrollbar::ScrollBar;
use crate::widgets::smooth_scroll::SmoothScroll;
use crate::widgets::title_bar::{NATIVE_CAPTION, TitleBar};

pub(crate) use general::{START_AT_SIGN_IN, START_AT_SIGN_IN_DESCRIPTION};
pub use shortcuts::{
    ALWAYS_AFTER_SETUP, KEY_AFTER_SETUP, KeySource, Listening, always_line, always_selector,
    failed_line, failed_selector,
};
pub(crate) use shortcuts::{PRINT_SCREEN_DESCRIPTION, PRINT_SCREEN_TITLE, Which, spaced};

/// Fixed navigation pane width, in DIPs.
pub const NAV_WIDTH: f32 = 220.0;
/// The width of every drop-down, in DIPs.
const SELECT_WIDTH: f32 = 200.0;
/// Maximum content width of a settings page so switches stay near their labels on wide monitors.
const PAGE_MAX_W: f32 = 1000.0;
/// The page's padding left and right, and the cards' room for their focus rings.
const PAGE_PAD_X: f32 = 36.0;

/// Test lookup (`VisualTestContext::debug_bounds`) of the line that says a change could not
/// be written; recorded only in test builds.
pub const PROBLEM_SELECTOR: &str = "settings-problem";
/// See [`PROBLEM_SELECTOR`]: its Try again, which writes the change again.
pub const RETRY_SELECTOR: &str = "settings-retry";
/// See [`PROBLEM_SELECTOR`]: the title of a change that could not be written.
pub const NOT_SAVED: &str = "Couldn\u{2019}t save the change";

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

/// Test lookup of the navigation's gliding selection fill card.
pub const NAV_SELECTION_SELECTOR: &str = "settings-nav-selection";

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

/// `part` of a page (its title, its body) at `pose`: lowered and faded while it comes in,
/// untouched at rest.
fn posed(part: Div, pose: Pose) -> AnyElement {
    if pose == Pose::REST {
        return part.into_any_element();
    }
    part.relative()
        .top(px(pose.offset_y))
        .when(pose.opacity < 1.0, |this| this.opacity(pose.opacity))
        .into_any_element()
}

/// A page's title above its cards (`live` exposes it as a level-1 heading).
fn title_block(page: Page, live: bool, cx: &App) -> Div {
    let title = page_title(page);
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
        .child(if live {
            div()
                .id(ElementId::from((
                    ElementId::from("settings-title"),
                    page.word(),
                )))
                .role(Role::Heading)
                .aria_level(1)
                .aria_label(title)
                .child(title)
                .into_any_element()
        } else {
            div().child(title).into_any_element()
        })
}

/// The column of a page's cards.
fn cards_column(body: Vec<AnyElement>) -> Div {
    div()
        .flex()
        .flex_col()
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

/// Cached derived display strings for a folder summary card: `(source_path, title, path)`.
type FolderCache = RefCell<Option<(String, SharedString, SharedString)>>;

/// Cached derived descriptions keyed by `(shortcuts.record, shortcuts.extra_record)`:
/// `(keys, combined_capture_desc, recording_enabled_desc, game_mode_desc)`.
type RecordKeyCache = RefCell<
    Option<(
        (Shortcut, Option<Shortcut>),
        SharedString,
        SharedString,
        SharedString,
    )>,
>;

/// A write keeps its model alive until the last batch finishes. If the
/// main window reopens earlier, it must join that queue. A weak handle
/// lets the model go with the last reply when the window stays closed.
struct Writing(gpui::WeakEntity<Model>);

impl gpui::Global for Writing {}

/// Whether a change that could not be saved still waits for Try again. Its model goes with
/// the window, so closing that gives the change up.
pub(crate) fn save_waits(cx: &App) -> bool {
    cx.try_global::<Writing>()
        .and_then(|w| w.0.upgrade())
        .is_some_and(|m| m.read(cx).retry.is_some())
}

/// The settings, Core's state and what the pages show besides.
pub(crate) struct Model {
    store: SettingsStore,
    core: Arc<dyn CoreLink>,
    /// Confirmed by Core, never inferred from a missing or invalid file value.
    audio: Option<snip_ipc::RecordingAudio>,
    audio_request: u64,
    /// Only the latest Windows check can change the warnings.
    windows_request: u64,
    open_with: Option<snip_ipc::OpenWithState>,
    open_with_request: u64,
    refresh_open_with: bool,
    #[cfg(test)]
    held_replies: Option<Vec<(u64, Option<SettingsStatus>)>>,
    #[cfg(test)]
    held_write: Option<(Settings, Option<SettingsStatus>)>,
    /// A reply explicitly lacked audio. Before any reply or when offline, use the file.
    audio_unavailable: bool,
    recording_page: bool,
    /// The last frame's page. Before the first frame and while two pages share
    /// the window, any change may need a redraw.
    drawn_page: Cell<Option<Page>>,
    /// Core's shortcuts are paused, as Core last said (or as just asked); `None` until it
    /// answers.
    paused: Option<bool>,
    /// Core has answered at least once since the window opened.
    answered: bool,
    /// Core did not answer the last time it was asked.
    core_down: bool,
    /// General's Try again is starting Core.
    starting: bool,
    /// First run is done, as Core last said; `None` until it answers.
    setup_done: Option<bool>,
    /// Windows has had a notification from Facet, so lists it in its notification
    /// settings; `None` until read.
    notified: Option<bool>,
    /// Task Manager's Startup apps has Facet turned off; `None` until read off the UI thread.
    startup_off: Option<bool>,
    /// PowerToys' Color Picker's key while PowerToys has it on, read off the UI thread with
    /// `notified`.
    powertoys_picker: Option<crate::powertoys::PowerToysKey>,
    /// The change last not written, and whether its bar offers Try again.
    problem: Option<(Problem, bool)>,
    /// Why the save folder did not open or the keyboard could not be listened to. Apart,
    /// so it never takes the place of a Try again.
    action_problem: Option<Problem>,
    /// The changes the last failed write held, which Try again writes again.
    retry: Option<Vec<Change>>,
    /// Changes shown but not yet handed to a write.
    queued: Vec<Change>,
    /// Changes being written now, off the UI thread; `None` while no write runs.
    writing: Option<Vec<Change>>,
    /// The file was read again on refresh or reopen while a reply was pending.
    read_during_write: bool,
    /// Requested on the first visit to Text recognition.
    languages: text::Languages,
    /// The Windows Screenshots folder, read the first time it is shown.
    windows_folder: OnceCell<String>,
    /// The Screen Recordings folder in Videos, read the first time it is shown.
    recordings_folder: OnceCell<String>,
    /// Cached `(title, path)` for the Screenshots folder summary card.
    screenshots_folder_cache: FolderCache,
    /// Cached `(title, path)` for the Recordings folder summary card.
    recordings_folder_cache: FolderCache,
    /// Cached formatted descriptions referencing `settings.shortcuts.record`.
    record_key_cache: RecordKeyCache,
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
    pub(crate) fn new(core: Arc<dyn CoreLink>, store: SettingsStore) -> Model {
        Model {
            store,
            core,
            audio: None,
            audio_request: 0,
            windows_request: 0,
            open_with: None,
            open_with_request: 0,
            refresh_open_with: true,
            #[cfg(test)]
            held_replies: None,
            #[cfg(test)]
            held_write: None,
            audio_unavailable: false,
            recording_page: false,
            drawn_page: Cell::new(None),
            paused: None,
            answered: false,
            core_down: false,
            starting: false,
            setup_done: None,
            notified: None,
            startup_off: None,
            powertoys_picker: None,
            problem: None,
            action_problem: None,
            retry: None,
            queued: Vec::new(),
            writing: None,
            read_during_write: false,
            languages: text::Languages::Unread,
            windows_folder: OnceCell::new(),
            recordings_folder: OnceCell::new(),
            screenshots_folder_cache: RefCell::new(None),
            recordings_folder_cache: RefCell::new(None),
            record_key_cache: RefCell::new(None),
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

    fn for_window(core: Arc<dyn CoreLink>, store: SettingsStore, cx: &mut App) -> Entity<Model> {
        if let Some(model) = cx.try_global::<Writing>().and_then(|w| w.0.upgrade())
            && model.read(cx).writing.is_some()
            && model.read(cx).store.path() == store.path()
        {
            model.update(cx, |m, cx| {
                m.stop_recording(cx);
                m.drawn_page.set(None);
                m.recording_page = false;
                m.core = core;
                // Keep fresh choices made outside the window, with both
                // the batch in flight and later clicks shown on top.
                m.read_during_write = true;
                m.store = store;
                m.show_pending();
            });
            return model;
        }
        cx.new(|_| Self::new(core, store))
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
        self.queue(Change::Other(Arc::new(f)), cx);
    }

    fn queue(&mut self, change: Change, cx: &mut Context<Self>) {
        let online = self.store.get().general.online;
        self.store.show(&change);
        let next = self.store.get().general.online;
        if next != online {
            updates::shared(cx).update(cx, |u, cx| {
                u.off_pending = next == Online::Off;
                if u.off_pending {
                    u.stop(cx);
                }
            });
        }
        let off = audio_changes(std::iter::once(&change)).turned_off();
        if off != Default::default()
            && (self.writing.is_some() || crate::home::OnlineWrite::pending(cx).is_some())
        {
            // Core hears of it now, not once the write under way ends: a recording started
            // meanwhile must not record it. Its own write follows, the same click again.
            let core = Arc::clone(&self.core);
            let tell = async move { drop(core.send(Request::SettingsStatus(off))) };
            cx.background_executor().spawn(tell).detach();
        }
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
            self.not_written(&unknown_folder(), None);
            return;
        };
        // A subsequent successful write clears Try again. Include a still
        // unsaved Off in that write, too.
        if self.retry.is_some() && updates::shared(cx).read(cx).off_pending {
            self.queued.push(Self::turn_off());
        }
        let batch = std::mem::take(&mut self.queued);
        self.writing = Some(batch.clone());
        let fallback = self.store.saved().clone();
        let core = Arc::clone(&self.core);
        // The write can run immediately. Its status might be read before
        // a shortcut change reaches Core, even if the click came first.
        let mut request = (!Pauses::current(cx).pending()).then_some(self.audio_request);
        // Keep the queue alive even if its window closes during this write.
        let model = cx.entity();
        cx.set_global(Writing(model.downgrade()));
        let order = crate::home::OnlineWrite::begin(cx);
        crate::app::write_started(cx);
        cx.spawn(async move |_, cx| {
            let written = order.await;
            let mut result = cx
                .background_executor()
                .spawn(async move { write_changes(&path, &batch, fallback, core.as_ref()) })
                .await;
            // An activation can race the write in either order. Keep the pending
            // switches visible until a read begun after both finishes. Never replay a click.
            if let Ok((_, answer)) = &mut result {
                while let Some((core, pauses)) = model.update(cx, |m, cx| {
                    (request != Some(m.audio_request)).then(|| {
                        request = Some(m.audio_request);
                        (Arc::clone(&m.core), Pauses::current(cx))
                    })
                }) {
                    pauses.wait().await;
                    *answer = cx
                        .background_executor()
                        .spawn(async move { core.settings_status(false) })
                        .await;
                }
            }
            let saved = result.is_ok();
            model.update(cx, |m, cx| {
                m.written(result, cx);
                drop(written);
            });
            // Not inside the update: it can end the program, which looks at the model.
            cx.update(|cx| crate::app::write_finished(saved, cx));
        })
        .detach();
    }

    /// A write ended: the settings show as the file holds them, with the changes still
    /// queued on top.
    fn written(
        &mut self,
        result: Result<(Settings, Option<SettingsStatus>), snip_settings::WriteError>,
        cx: &mut Context<Self>,
    ) {
        #[cfg(test)]
        if self.held_replies.is_some()
            && let Ok(done) = result
        {
            self.held_write = Some(done);
            return;
        }
        let batch = self.writing.take();
        let read = std::mem::take(&mut self.read_during_write);
        let before = self.store.saved().general.open_with;
        match result {
            Ok((settings, status)) => {
                if settings.general.online == Online::Off {
                    updates::shared(cx).update(cx, |u, _| u.off_pending = false);
                }
                // A manual edit can land on either side of the write.
                // Recheck only when a later read and this reply disagree.
                let recheck = read && self.store.saved() != &settings;
                self.store
                    .settle((!recheck).then_some(settings), &self.queued);
                self.open_with_saved(before);
                self.problem = None;
                self.action_problem = None;
                self.retry = None;
                let request = self.next_status_request();
                self.receive_status(request, status, cx);
            }
            Err(e) => {
                self.store.settle(None, &self.queued);
                self.open_with_saved(before);
                self.not_written(&e, batch);
                self.ask_status(false, cx);
            }
        }
        self.follow_updates(cx);
        self.write_queued(cx);
        cx.notify();
    }

    fn turn_off() -> Change {
        Change::Other(Arc::new(|s| s.general.online = Online::Off))
    }

    fn follow_updates(&mut self, cx: &mut Context<Self>) {
        updates::shared(cx).update(cx, |u, cx| {
            if u.off_pending {
                // A failed save or a refresh reads the old yes from disk.
                self.store.show(&Self::turn_off());
                if self.writing.is_none() && self.queued.is_empty() {
                    self.retry.get_or_insert_with(|| vec![Self::turn_off()]);
                    self.problem = Some((Problem {
                        title: "Online access is off in this window",
                        message: "Facet couldn\u{2019}t save this choice. Try again before closing.",
                    }, true));
                }
            }
            u.follow(&self.store, cx);
            u.window_in_front(&self.core, cx);
        });
    }

    /// Says the change was not written, in words of its cause (the error goes to the log);
    /// `batch`, the changes it held, is what Try again writes again.
    fn not_written(&mut self, e: &snip_settings::WriteError, batch: Option<Vec<Change>>) {
        warn!("settings: not written: {e}");
        let retry = batch.is_some();
        self.retry = batch;
        self.problem = Some((settings_not_written(NOT_SAVED, e), retry));
    }

    /// Try again: the changes the failed write held are shown and written again, before any
    /// made since. The bar stays until a write succeeds.
    pub(crate) fn retry_write(&mut self, cx: &mut Context<Self>) {
        let Some(mut batch) = self.retry.take() else {
            return;
        };
        for change in &mut batch {
            change.asked_again();
            self.store.show(change);
        }
        for change in &self.queued {
            self.store.show(change);
        }
        batch.append(&mut self.queued);
        self.queued = batch;
        self.write_queued(cx);
        cx.notify();
    }

    fn show_pending(&mut self) {
        for change in self.writing.iter().flatten().chain(&self.queued) {
            self.store.show(change);
        }
    }

    /// Reads the settings file again; the changes still on their way show on top.
    fn reload(&mut self, cx: &mut Context<Self>) {
        let before = self.store.get().clone();
        // The user can restore exactly the bytes from before this write.
        self.read_during_write |= self.writing.is_some();
        let saved = self.store.saved().general.open_with;
        self.store.reload();
        self.open_with_saved(saved);
        self.show_pending();
        if *self.store.get() != before {
            cx.notify();
        }
        self.follow_updates(cx);
    }

    // A queued click can be ahead of the file. Retry can write without a click.
    fn open_with_saved(&mut self, before: bool) {
        if self.store.saved().general.open_with != before {
            self.refresh_open_with = true;
            self.open_with_request += 1;
            self.open_with = Some(snip_ipc::OpenWithState::Pending);
        }
    }

    fn receive_status(
        &mut self,
        request: u64,
        status: Option<SettingsStatus>,
        cx: &mut Context<Self>,
    ) {
        #[cfg(test)]
        if let Some(held) = &mut self.held_replies {
            held.push((request, status));
            return;
        }
        if request != self.audio_request {
            return;
        }
        let before = self.shown_audio();
        let deferred = status.as_ref().is_some_and(|s| s.deferred);
        let reply = status.map(|s| s.reply);
        self.audio = match &reply {
            Some(Reply::Status { audio, .. }) => *audio,
            _ => None,
        };
        self.audio_unavailable = reply.is_some() && self.audio.is_none();
        if matches!(self.drawn_page.get(), None | Some(Page::Recording))
            && self.shown_audio() != before
        {
            cx.notify();
        }
        self.show_status(reply, cx);
        if !self.core_down
            && matches!(self.drawn_page.get(), None | Some(Page::General))
            && std::mem::take(&mut self.refresh_open_with)
        {
            self.ask_open_with(cx);
        }

        if deferred && self.recording_page {
            cx.spawn(async move |model, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(500))
                    .await;
                let _ = model.update(cx, |m, cx| {
                    if m.recording_page && request == m.audio_request {
                        m.ask_status(false, cx);
                    }
                });
            })
            .detach();
        }
    }

    /// Keep a stable switch throughout reads and writes. Overlay only the keys
    /// actually clicked, since the other live value may differ from the file.
    fn shown_audio(&self) -> Option<RecordingAudio> {
        let pending = audio_changes(self.writing.iter().flatten().chain(&self.queued));
        if self.audio_unavailable && pending == snip_ipc::AudioChanges::default() {
            return None;
        }
        let file = &self.settings().recording;
        let base = self.audio.unwrap_or(RecordingAudio {
            microphone: file.microphone,
            system_sound: file.system_sound,
        });
        Some(RecordingAudio {
            microphone: pending.microphone.map_or(base.microphone, |c| c.value),
            system_sound: pending.system_sound.map_or(base.system_sound, |c| c.value),
        })
    }

    fn next_status_request(&mut self) -> u64 {
        self.audio_request += 1;
        self.audio_request
    }

    /// Refresh off the UI thread, keeping the previous answer usable until a new
    /// one arrives. A refresh never repeats a click.
    fn ask_status(&mut self, start: bool, cx: &mut Context<Self>) {
        let mut request = self.next_status_request();
        let core = Arc::clone(&self.core);
        let pauses = Pauses::current(cx);
        cx.spawn(async move |model, cx| {
            pauses.wait().await;
            let (mut status, retry) = cx
                .background_executor()
                .spawn(async move {
                    let status = core.settings_status(false);
                    let retry = start && status.is_none() && core.start_if_needed();
                    (status, retry.then_some(core))
                })
                .await;
            if let Some(core) = retry {
                // An activation or page change may have seen no server while
                // Core was starting. Order the retry when it actually begins.
                let Ok((next, pauses)) =
                    model.update(cx, |m, cx| (m.next_status_request(), Pauses::current(cx)))
                else {
                    return;
                };
                request = next;
                pauses.wait().await;
                status = cx
                    .background_executor()
                    .spawn(async move { core.settings_status(false) })
                    .await;
            }
            let _ = model.update(cx, |m, cx| {
                if start && m.starting {
                    m.starting = false;
                    cx.notify();
                }
                m.receive_status(request, status, cx);
            });
        })
        .detach();
    }

    /// General's Try again: starts Core (its button says "Starting…" meanwhile).
    pub(super) fn start_core(&mut self, cx: &mut Context<Self>) {
        if self.starting {
            return;
        }
        self.starting = true;
        cx.notify();
        self.ask_status(true, cx);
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
        if let Some(done) = setup_done {
            crate::app::note_setup_status(done, cx);
        }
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
        // The setup bar can appear on any page. Only General and Shortcuts
        // show the other changes in this reply.
        let redraw = matches!(
            self.drawn_page.get(),
            None | Some(Page::General | Page::Shortcuts)
        ) || (self.setup_done == Some(false)) != (setup_done == Some(false));
        self.hook_alive = hook_alive;
        self.paused = paused;
        self.answered = answered;
        self.core_down = core_down;
        self.setup_done = setup_done;
        self.always = always;
        self.failed = failed;
        if redraw {
            cx.notify();
        }
    }

    /// The pause switch: shows the new state at once, sends `Pause` or `Resume`, then shows
    /// the state Core reports.
    fn set_paused(&mut self, pause: bool, cx: &mut Context<Self>) {
        self.paused = Some(pause);
        cx.notify();
        let request = self.next_status_request();
        let (_, command) = Pauses::change(
            Arc::clone(&self.core),
            pause,
            |core| core.settings_status(false),
            cx,
        );
        cx.spawn(async move |model, cx| {
            let status = cx.background_executor().spawn(command).await;
            let _ = model.update(cx, |m, cx| m.receive_status(request, status, cx));
        })
        .detach();
    }

    /// Reads off the UI thread whether Windows has had a notification from Facet, whether
    /// Task Manager's Startup apps has disabled Facet's Run entry, and PowerToys' Color
    /// Picker's key while it is on.
    fn check_notified(&mut self, cx: &mut Context<Self>) {
        let request = self.next_windows_request();
        cx.spawn(async move |model, cx| {
            let (notified, startup_off, powertoys_picker) = cx
                .background_executor()
                .spawn(async move {
                    (
                        snip_win::windows_records::has_notified(&RegistryStore),
                        snip_win::windows_records::startup_off_in_windows(),
                        crate::powertoys::color_picker_key(),
                    )
                })
                .await;
            let _ = model.update(cx, |m, cx| {
                m.receive_windows_status(request, notified, startup_off, powertoys_picker, cx);
            });
        })
        .detach();
    }

    fn next_windows_request(&mut self) -> u64 {
        self.windows_request += 1;
        self.windows_request
    }

    fn receive_windows_status(
        &mut self,
        request: u64,
        notified: bool,
        startup_off: bool,
        powertoys_picker: Option<crate::powertoys::PowerToysKey>,
        cx: &mut Context<Self>,
    ) {
        if request == self.windows_request {
            self.show_windows_status(notified, startup_off, powertoys_picker, cx);
        }
    }

    fn show_windows_status(
        &mut self,
        notified: bool,
        startup_off: bool,
        powertoys_picker: Option<crate::powertoys::PowerToysKey>,
        cx: &mut Context<Self>,
    ) {
        let redraw = match self.drawn_page.get() {
            None => {
                self.notified != Some(notified)
                    || self.startup_off != Some(startup_off)
                    || self.powertoys_picker != powertoys_picker
            }
            // Until Windows answers, neither warning is shown.
            Some(Page::General) => {
                self.notified.unwrap_or(true) != notified
                    || self.startup_off.unwrap_or(false) != startup_off
            }
            Some(Page::Shortcuts) => self.powertoys_picker != powertoys_picker,
            _ => false,
        };
        self.notified = Some(notified);
        self.startup_off = Some(startup_off);
        self.powertoys_picker = powertoys_picker;
        if redraw {
            cx.notify();
        }
    }

    /// Opens Windows' Notifications page, where priority notifications are set. Windows
    /// lists Facet there only once it has had a notification from it: until then Core is
    /// asked for one first, and the page opens once Windows has taken it (or after
    /// [`NOTIFIED_WAIT`]). Off the UI thread.
    pub(crate) fn open_priority_settings(&mut self, cx: &mut Context<Self>) {
        self.next_windows_request();
        let core = Arc::clone(&self.core);
        cx.spawn(async move |model, cx| {
            cx.background_executor()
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
                })
                .await;
            // Activation may have read the old state while the command ran.
            // Refresh all three checks, including any we invalidated above.
            let _ = model.update(cx, |m, cx| m.check_notified(cx));
        })
        .detach();
    }

    /// Reads the installed recognition languages off the UI thread, once.
    fn load_languages(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.languages, text::Languages::Unread) {
            return;
        }
        self.languages = text::Languages::Loading;
        cx.spawn(async move |model, cx| {
            let languages = cx
                .background_executor()
                .spawn(async move { text::Languages::loaded(&snip_win::ocr_languages()) })
                .await;
            let _ = model.update(cx, |m, cx| {
                m.languages = languages;
                cx.notify();
            });
        })
        .detach();
    }

    /// The Windows Screenshots folder, for the folder row while `folder` is empty.
    fn windows_folder(&self) -> &str {
        self.windows_folder.get_or_init(windows_folder_text)
    }

    /// The Screen Recordings folder in Videos, for the folder row while `recording.folder`
    /// is empty. Only where it is: the folder is made by the first save, never here.
    fn recordings_folder(&self) -> &str {
        self.recordings_folder.get_or_init(recordings_folder_text)
    }

    /// Reads both folders' names off the UI thread as the settings window is made, so the
    /// first frame of the Screenshots or Recording page does not wait for the process's first
    /// known-folder lookup (about 1.3 ms). A page drawn before they are in reads them itself,
    /// as before; the same text either way.
    fn warm_folders(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |model, cx| {
            let (windows, recordings) = cx
                .background_executor()
                .spawn(async move { (windows_folder_text(), recordings_folder_text()) })
                .await;
            let _ = model.update(cx, |m, _| {
                // Already read by a page drawn meanwhile: the same text, kept.
                let _ = m.windows_folder.set(windows);
                let _ = m.recordings_folder.set(recordings);
            });
        })
        .detach();
    }

    /// Cached `(title, path)` for a folder summary card, recomputed only when the folder
    /// path changes (zero `Path::components()` / `String` allocations on repeat renders).
    fn cached_folder_display(cache: &FolderCache, source: &str) -> (SharedString, SharedString) {
        if let Some((cached_src, title, path)) = cache.borrow().as_ref()
            && cached_src == source
        {
            return (title.clone(), path.clone());
        }
        let title: SharedString = screenshots::folder_title(source).into();
        let path: SharedString = source.to_owned().into();
        *cache.borrow_mut() = Some((source.to_owned(), title.clone(), path.clone()));
        (title, path)
    }

    /// Cached `(title, path)` for the Screenshots folder summary card.
    pub(super) fn screenshots_folder_display(&self) -> (SharedString, SharedString) {
        let custom = &self.settings().screenshots.folder;
        let source = if custom.is_empty() {
            self.windows_folder()
        } else {
            custom.as_str()
        };
        Self::cached_folder_display(&self.screenshots_folder_cache, source)
    }

    /// Cached `(title, path)` for the Recordings folder summary card.
    pub(super) fn recordings_folder_display(&self) -> (SharedString, SharedString) {
        let custom = &self.settings().recording.folder;
        let source = if custom.is_empty() {
            self.recordings_folder()
        } else {
            custom.as_str()
        };
        Self::cached_folder_display(&self.recordings_folder_cache, source)
    }

    fn record_key_descriptions(&self) -> (SharedString, SharedString, SharedString) {
        let shortcuts = &self.settings().shortcuts;
        let current = (shortcuts.record, shortcuts.extra_record);
        if let Some((cached, combined, enabled, game_mode)) =
            self.record_key_cache.borrow().as_ref()
            && *cached == current
        {
            return (combined.clone(), enabled.clone(), game_mode.clone());
        }
        let record_key = spaced(&current.0.to_string());
        let active_key = recording::active_record_key(shortcuts);
        let combined: SharedString = format!(
            "Select an area first, then copy, mark up, scan text or record it. {record_key} records as soon as you select an area."
        )
        .into();
        let enabled: SharedString =
            format!("Off hides recording and leaves {record_key} to Windows").into();
        let game_mode: SharedString = format!(
            "Records full-screen games right away with {active_key}; browsers keep the overlay"
        )
        .into();
        *self.record_key_cache.borrow_mut() = Some((
            current,
            combined.clone(),
            enabled.clone(),
            game_mode.clone(),
        ));
        (combined, enabled, game_mode)
    }

    /// Cached description for `screenshots.unified_overlay` (avoids per-frame `format!`).
    pub(super) fn combined_capture_description(&self) -> SharedString {
        self.record_key_descriptions().0
    }

    /// Cached description for `recording.enabled` (avoids per-frame `format!`).
    pub(super) fn recording_enabled_description(&self) -> SharedString {
        self.record_key_descriptions().1
    }

    /// Cached description for `recording.game_mode` (avoids per-frame `format!`).
    pub(super) fn recording_game_mode_description(&self) -> SharedString {
        self.record_key_descriptions().2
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
    /// How many times another page was chosen (the scrollbar starts again with each page).
    page_switches: usize,
    /// A page change under way, and how far the page going was scrolled.
    turn: Option<(Turn<usize>, Pixels)>,
    /// Settings has been drawn: a page chosen before (at the window's opening) is simply
    /// there.
    drawn: bool,
    /// The page's scroll, to draw the line under the title while it is scrolled.
    page_scroll: ScrollHandle,
    /// The navigation's items, for the keyboard (the arrows move between them).
    nav_focus: Vec<FocusHandle>,
    /// The back button's action, when Settings shares the window with Home.
    back: Option<Back>,
    /// Whether `SettingsWindow` renders its own integrated 48-DIP TitleBar (standalone mode);
    /// `MainWindow` sets this to `false` because `MainWindow` hosts the fixed TitleBar above
    /// the drill-in content box.
    own_title_bar: bool,
    /// Whether Settings is the active view in its window (`false` while pre-built ahead
    /// behind Home or after turning back to Home).
    shown: bool,
    /// Core's state was asked for, starting Core if it did not answer.
    asked: bool,
    /// The rise of the navigation and the page as Settings comes in: how far below their
    /// place they began, and when (`None`: held there, at rest once it is 0).
    rise: (f32, Option<Instant>),
    _subscriptions: Vec<Subscription>,
}

/// The Windows Screenshots folder's path as the folder row shows it, or Snipping Tool's own
/// words for it when Windows does not know it.
fn windows_folder_text() -> String {
    snip_win::screenshots_folder()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|e| {
            warn!("settings: no Screenshots folder: {e}");
            // Snipping Tool's own words for it (`SettingTitle_AutoSaveScreenshotsSub`).
            "Pictures > Screenshots".to_owned()
        })
}

/// The Screen Recordings folder's path in Videos as the folder row shows it, or Snipping
/// Tool's folder name when Windows does not know Videos.
fn recordings_folder_text() -> String {
    snip_win::recordings_path("")
        .map(|p| p.display().to_string())
        .unwrap_or_else(|e| {
            warn!("settings: no Screen Recordings folder: {e}");
            // Snipping Tool's folder name (`AutoSaveRecordingsLocation`) in Videos.
            "Videos > Screen Recordings".to_owned()
        })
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
        Self::new_with_shown(core, store, page, true, window, cx)
    }

    /// Pre-builds Settings hidden behind Home (`MainWindow::settings_ahead` or `show_page`
    /// before `show`): warms the folder paths off the UI thread, and defers Core status and
    /// registry/PowerToys checks until [`SettingsWindow::entered`].
    pub(crate) fn new_hidden(
        core: Arc<dyn CoreLink>,
        store: SettingsStore,
        page: Option<Page>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SettingsWindow {
        Self::new_with_shown(core, store, page, false, window, cx)
    }

    fn new_with_shown(
        core: Arc<dyn CoreLink>,
        store: SettingsStore,
        page: Option<Page>,
        shown: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SettingsWindow {
        let model = Model::for_window(core, store, cx);
        if let Some(done) = crate::home::OnlineWrite::pending(cx) {
            let settings = model.downgrade();
            cx.spawn(async move |_, cx| {
                let _ = done.recv().await;
                let _ = settings.update(cx, |m, cx| m.reload(cx));
            })
            .detach();
        }
        let observe = cx.observe_in(&model, window, |_, _, _, cx| {
            cx.notify();
        });
        let updates = updates::shared(cx);
        let about = page_index(Some(Page::About));
        let watch_updates = cx.observe(&updates, move |this, _, cx| {
            if this.shown && this.page_ix == about {
                cx.notify();
            }
        });
        let close = shortcuts::stop_on_close(&model, window, cx);
        let activation = cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active() {
                // The recorder takes the whole keyboard: never while the user is elsewhere.
                this.model.update(cx, |m, cx| m.stop_recording(cx));
            } else if this.shown {
                this.model.update(cx, |m, cx| {
                    m.reload(cx);
                    m.refresh_open_with = true;
                    m.ask_status(false, cx);
                    m.check_notified(cx);
                });
            }
        });
        model.update(cx, |m, cx| {
            if shown {
                m.recording_page = page == Some(Page::Recording);
                m.follow_updates(cx);
                m.ask_status(true, cx);
                m.check_notified(cx);
            }
            m.warm_folders(cx);
        });
        SettingsWindow {
            model,
            page_ix: page_index(page),
            page_switches: 0,
            turn: None,
            drawn: false,
            page_scroll: ScrollHandle::new(),
            nav_focus: shown_pages().map(|_| cx.focus_handle()).collect(),
            back: None,
            own_title_bar: true,
            shown,
            asked: shown,
            rise: (0.0, None),
            _subscriptions: vec![observe, activation, close, watch_updates],
        }
    }

    /// Whether both folder rows' names are read (tests: they are read off the UI thread as
    /// the window is made, before any page shows them).
    pub fn folder_names_read(&self, cx: &App) -> bool {
        let m = self.model.read(cx);
        m.windows_folder.get().is_some() && m.recordings_folder.get().is_some()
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

    /// Snapshot of Settings's already-loaded settings store so Home can be created without a
    /// redundant synchronous disk read on the UI thread.
    pub(crate) fn store_snapshot(&self, cx: &App) -> SettingsStore {
        self.model.read(cx).store.clone_snapshot()
    }

    /// The window turned to this view again: the settings file and Core's state are read
    /// again, as on the window's activation, and the focus goes to the page's item. The first
    /// time it waits for a Core that is still starting, as a window opened here does.
    pub(crate) fn entered(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shown = true;
        let first = !std::mem::replace(&mut self.asked, true);
        self.model.update(cx, |m, cx| {
            m.reload(cx);
            m.recording_page = shown_pages().nth(self.page_ix) == Some(Page::Recording);
            m.refresh_open_with = true;
            m.ask_status(first, cx);
            m.check_notified(cx);
        });
        self.focus_nav(window, cx);
    }

    /// The window turned to this view: its page shows without a page change of its own
    /// (none fades out under it), and with `rise` (animations on: how far below their place
    /// they begin, and when), the navigation and the page rise into place together.
    pub(crate) fn drill_in(&mut self, rise: Option<(f32, Instant)>, cx: &mut Context<Self>) {
        self.turn = None;
        self.rise = rise.map_or((0.0, None), |(from, at)| (from, Some(at)));
        cx.notify();
    }

    /// How far below their place the navigation and the page are at `now` as Settings
    /// comes in.
    fn rise_at(&self, now: Instant) -> f32 {
        match self.rise {
            (from, Some(at)) => drill::rise(from, now.saturating_duration_since(at)),
            (held, None) => held,
        }
    }

    /// The strengths of a page change at `now`: the page coming and the page going (`1` and
    /// `0` at rest).
    pub fn page_strengths(&self, now: Instant) -> (f32, f32) {
        match self.turn.as_ref().and_then(|(t, _)| t.sample(now)) {
            Some(pose) => (
                pose.coming.opacity,
                pose.going.map_or(0.0, |(_, p)| p.opacity),
            ),
            None => (1.0, 0.0),
        }
    }

    /// The navigation and the page are still rising into place as Settings comes in.
    pub fn rising(&self) -> bool {
        self.rise.1.is_some()
    }

    /// Puts the keyboard focus on the navigation's item of the page shown.
    pub(crate) fn focus_nav(&self, window: &mut Window, cx: &mut App) {
        if let Some(focus) = self.nav_focus.get(self.page_ix) {
            window.focus(focus, cx);
        }
    }

    /// The window turns away from this view: a shortcut being recorded stops, and the
    /// navigation and the page stay where they are while Settings fades away.
    pub(crate) fn left(&mut self, cx: &mut Context<Self>) {
        self.shown = false;
        let now = cx.background_executor().now();
        self.rise = (self.rise_at(now), None);
        self.model.update(cx, |m, cx| {
            m.recording_page = false;
            m.stop_recording(cx);
        });
    }

    /// A shortcut is being recorded (the recorder has the keyboard, Esc included).
    pub(crate) fn recording(&self, cx: &App) -> bool {
        self.model.read(cx).recording.is_some()
    }

    /// Shows `page`.
    pub fn show_page(&mut self, page: Page, cx: &mut Context<Self>) {
        self.choose(page_index(Some(page)), cx);
    }

    /// Shows the page at `ix` in the list.
    fn choose(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix != self.page_ix {
            let now = cx.background_executor().now();
            // Each page opens at its top; one turned back to while it still shows, going,
            // comes back as far down as it is on the screen.
            let top = self
                .turn
                .as_ref()
                .and_then(|(t, scroll)| Some((t.sample(now)?.going?.0, *scroll)))
                .filter(|(going, _)| *going == ix)
                .map_or(px(0.0), |(_, scroll)| scroll);
            self.turn = (self.drawn && !cx.reduce_motion()).then(|| {
                let prev = self.turn.as_ref().map(|(t, _)| t);
                let turn = Turn::start(prev, self.page_ix, ix, self.rise_at(now), now);
                // The page going keeps its scroll: the one shown now, or the one it had
                // when it began to go.
                let scroll = match &self.turn {
                    Some((_, scroll)) if turn.from != self.page_ix => *scroll,
                    _ => self.page_scroll.offset().y,
                };
                (turn, scroll)
            });
            self.page_ix = ix;
            self.page_switches += 1;
            self.page_scroll.set_offset(gpui::point(px(0.0), top));
            // A shortcut being recorded belongs to the page left (an open menu goes with it).
            self.model.update(cx, |m, cx| {
                m.stop_recording(cx);
                m.recording_page = self.shown && shown_pages().nth(ix) == Some(Page::Recording);
                m.refresh_open_with = self.shown && shown_pages().nth(ix) == Some(Page::General);
                if m.recording_page || m.refresh_open_with {
                    m.ask_status(false, cx);
                }
            });
        }
        cx.notify();
    }

    /// The arrows in the navigation: the next or previous page, chosen and focused, as in
    /// Windows' Settings.
    fn on_nav_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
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
    fn body(&self, page: Page, cx: &mut App) -> Vec<AnyElement> {
        match page {
            Page::General => general::page(&self.model, cx),
            Page::Shortcuts => shortcuts::page(&self.model, cx),
            Page::Screenshots => screenshots::page(&self.model, cx),
            Page::Recording => recording::page(&self.model, cx),
            Page::Text => text::page(&self.model, cx),
            Page::About => about::page(&self.model, cx),
        }
    }

    /// The page at `ix` going, at `pose`, scrolled by `scroll_y` as it was: drawn under the
    /// new page and deaf to the pointer.
    fn leaving_page(&self, ix: usize, scroll_y: Pixels, pose: Pose, cx: &mut App) -> AnyElement {
        let page = shown_pages().nth(ix).unwrap_or(Page::General);
        div()
            .flex()
            .flex_col()
            .id(("settings-page-leaving", ix))
            .absolute()
            .inset_0()
            .overflow_hidden()
            .opacity(pose.opacity)
            .child(lowered(title_block(page, false, cx), pose.offset_y))
            .child(
                div().flex_1().min_h_0().w_full().overflow_hidden().child(
                    cards_column(self.body(page, cx))
                        .relative()
                        .top(scroll_y + px(pose.offset_y)),
                ),
            )
            .child(div().absolute().inset_0().occlude())
            .into_any_element()
    }

    /// The bars of what went wrong, each folding in and out on its own.
    fn problems(&self, window: &mut Window, cx: &mut App) -> [Fold; 2] {
        let m = self.model.read(cx);
        let action = m.action_problem.map(|problem| (problem, false));
        [("settings-action", action), (PROBLEM_SELECTOR, m.problem)].map(|(id, problem)| {
            let showing = problem.is_some();
            // The bar keeps its words while it folds away.
            let problem = kept(&ElementId::from(id), problem, window, cx);
            let body = problem.map(|(problem, retry)| {
                let bar = problem
                    .bar()
                    .id((ElementId::from(id), "bar"))
                    .inert(!showing);
                let bar = if retry {
                    let model = self.model.clone();
                    let again = PushButton::new("settings-retry")
                        .label(crate::home::TRY_AGAIN)
                        .on_click(move |_, _, cx| {
                            model.update(cx, |m, cx| m.retry_write(cx));
                        });
                    bar.action(if showing {
                        again.test_selector(RETRY_SELECTOR)
                    } else {
                        again.inert()
                    })
                } else {
                    bar
                };
                div()
                    .when(showing, |this| this.debug_selector(|| id.into()))
                    .px(px(PAGE_PAD_X))
                    .pt(px(8.0))
                    .pb(px(12.0))
                    .child(bar)
                    .into_any_element()
            });
            Fold::new(id, showing, body)
        })
    }

    /// Fixed 220-DIP navigation pane on the Mica: gliding [`NavSelection`] card behind items
    /// and 200/300 ms stretching [`NavPill`] along the chosen item's left edge, `rise` DIPs
    /// below its place as Settings comes in.
    fn nav(&self, rise: f32, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let total = shown_pages().count();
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
                .position(ix + 1, total)
                .prefixed_selector("settings-nav-", page.word())
                .on_click(cx.listener(move |this, _, _, cx| this.choose(ix, cx)));
                item.into_any_element()
            })
            .collect();
        let selection = NavSelection::new(self.page_ix).test_selector(NAV_SELECTION_SELECTOR);
        let pill = NavPill::new(self.page_ix).test_selector(NAV_PILL_SELECTOR);
        div()
            .flex()
            .flex_col()
            .id("settings-nav")
            .flex_none()
            .w(px(NAV_WIDTH))
            .h_full()
            .pt(px(8.0))
            .px(px(10.0))
            .on_key_down(cx.listener(Self::on_nav_key))
            .child(
                div()
                    .id("settings-nav-list")
                    .role(Role::TabList)
                    .aria_label("Settings pages")
                    .aria_orientation(Orientation::Vertical)
                    .relative()
                    .flex()
                    .flex_col()
                    .gap(px(NAV_ITEM_GAP))
                    .when(rise > 1e-3, |this| this.top(px(rise)))
                    .child(selection)
                    .children(items)
                    .child(pill),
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
        if page == Page::Text && matches!(self.model.read(cx).languages, text::Languages::Unread) {
            let model = self.model.clone();
            cx.defer(move |cx| model.update(cx, |m, cx| m.load_languages(cx)));
        }
        // Settings coming in (its navigation and page rise together) and a page change (the
        // page going fades under the page coming, which rises in), while they run.
        let now = cx.background_executor().now();
        let reduced = cx.reduce_motion();
        if reduced {
            self.rise = (0.0, None);
            self.turn = None;
        }
        let rise = self.rise_at(now);
        match self.rise {
            (_, Some(at)) if now.saturating_duration_since(at) < drill::RISE_SPAN => {
                window.request_animation_frame();
            }
            (_, Some(_)) => self.rise = (0.0, None),
            _ => {}
        }
        let turn = self
            .turn
            .as_ref()
            .and_then(|(t, scroll)| t.sample(now).map(|pose| (pose, *scroll)));
        if turn.is_some() {
            window.request_animation_frame();
        } else {
            self.turn = None;
        }
        self.model
            .read(cx)
            .drawn_page
            .set(turn.is_none().then_some(page));
        self.drawn = true;
        // The page coming: on its turn's pose while one runs, else where Settings' rise has it.
        let page_pose = turn.map_or(
            Pose {
                opacity: 1.0,
                offset_y: rise,
            },
            |(pose, _)| pose.coming,
        );
        let body: Vec<AnyElement> = self.body(page, cx);
        let setup_due = self.model.read(cx).setup_done == Some(false);
        let p = palette(cx);
        let nav = self.nav(rise, cx);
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
        let page_area = posed(page_area, page_pose);
        let leaving = turn.and_then(|(pose, scroll)| {
            pose.going
                .map(|(ix, going)| self.leaving_page(ix, scroll, going, cx))
        });
        // Plane 2: elevated content layer (`LayerOnMicaBaseAltFillColorDefault`) lifting cleanly
        // off the transparent Mica Alt title bar + sidebar with an 8 px top-left corner and a
        // subtle 1 px top specular highlight (omitted in High Contrast).
        let layer = div()
            .flex()
            .flex_col()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(p.layer)
            .border_t_1()
            .border_l_1()
            .rounded_tl(px(crate::theme::RADIUS_SURFACE))
            .border_color(p.layer_stroke)
            .when(!p.high_contrast, |this| {
                this.shadow(vec![
                    BoxShadow::new(px(1.0), px(1.0), p.layer_highlight).inset(),
                ])
            })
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
                        .child(
                            crate::home::setup_bar(
                                "settings-finish-setup",
                                setup_due.then_some(FINISH_SETUP_SELECTOR),
                            )
                            .id("settings-setup-bar")
                            .accessible_text(format!(
                                "{}. {}",
                                crate::home::SETUP_TITLE,
                                crate::home::SETUP_MESSAGE,
                            ))
                            .inert(!setup_due),
                        )
                        .into_any_element(),
                ),
            ))
            .child(posed(
                title_block(page, true, cx).debug_selector(move || page_selector(page)),
                page_pose,
            ))
            .child(page_area)
            .children(self.problems(window, cx));
        let title_bar = (self.own_title_bar && NATIVE_CAPTION).then(|| {
            let mut bar = TitleBar::new("settings-title-bar", "Settings");
            if let Some(back) = self.back.clone() {
                bar = bar.back(BACK, BACK_SELECTOR, move |_, window, cx| back(window, cx));
            }
            bar
        });
        let main_row = div()
            .relative()
            .flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(nav)
            .child(layer);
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

/// A card whose switch is bound to one always-enabled setting (skips keyed `"greyed"`
/// animation state on both [`SettingsCard`] and [`Toggle`]).
pub(crate) fn switch_card(
    model: &Entity<Model>,
    key: &'static str,
    title: &'static str,
    get: fn(&Settings) -> bool,
    set: fn(&mut Settings, bool),
    cx: &App,
) -> SettingsCard {
    let on = get(model.read(cx).settings());
    let model = model.clone();
    SettingsCard::new(key, title).child(switch_opt(key, title, on, None, move |v, cx| {
        model.update(cx, |m, cx| m.set(move |s| set(s, v), cx));
    }))
}

/// A card whose switch is bound to a dependent setting that may disable and grey out.
pub(crate) fn switch_card_disabled(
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
        .child(switch_opt(key, title, on, Some(disabled), move |v, cx| {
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
    switch_opt(key, title, on, Some(disabled), changed)
}

fn switch_opt(
    key: &'static str,
    title: &'static str,
    on: bool,
    disabled: Option<bool>,
    changed: impl Fn(bool, &mut App) + 'static,
) -> Toggle {
    let toggle = Toggle::new(key, title)
        .checked(on)
        .setting_selector(key)
        .on_change(move |v, _, cx| changed(v, cx));
    match disabled {
        Some(d) => toggle.disabled(d),
        None => toggle,
    }
}

#[test]
fn confirmed_audio_keeps_the_other_live_switch_during_a_write() {
    let core = crate::client::CoreClient::on_pipe("unused".into());
    let store = SettingsStore::open(None, Box::new(core));
    let core = Arc::new(crate::client::CoreClient::on_pipe("unused".into()));
    let mut model = Model::new(core, store);
    assert_eq!(model.audio, None);
    let live = RecordingAudio {
        microphone: true,
        system_sound: false,
    };
    model.audio = Some(live);
    assert!(!model.settings().recording.microphone);
    assert_eq!(model.shown_audio(), Some(live));
    let click = snip_ipc::AudioChoice::now(false);
    model.queued.push(Change::Microphone(click));
    let shown = RecordingAudio {
        microphone: false,
        ..live
    };
    assert_eq!(model.shown_audio(), Some(shown));
    model.writing = Some(std::mem::take(&mut model.queued));
    assert_eq!(model.shown_audio(), Some(shown));
    model.audio = Some(RecordingAudio {
        system_sound: true,
        ..live
    });
    assert_eq!(
        model.shown_audio(),
        Some(RecordingAudio {
            system_sound: true,
            ..shown
        })
    );
    assert_eq!(
        audio_changes(model.writing.iter().flatten()).microphone,
        Some(click)
    );
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod audio_tests {
    use super::*;
    use gpui::{Modifiers, TestAppContext, VisualTestContext, size};
    use snip_ipc::{IpcError, RecordingAudio};

    struct Fake;

    impl crate::client::Tell for Fake {
        fn tell(&self, _: Request) {}
    }

    impl CoreLink for Fake {
        fn send(&self, request: Request) -> Result<Reply, IpcError> {
            let sound = match request {
                Request::SettingsStatus(audio) => {
                    audio.system_sound.is_none_or(|click| click.value)
                }
                _ => true,
            };
            Ok(Reply::Status {
                audio: Some(RecordingAudio {
                    microphone: false,
                    system_sound: sound,
                }),
                paused: false,
                recording: false,
                hook_alive: true,
                version: "test".into(),
                always: Always::Off,
                failed_shortcuts: vec![],
                first_run_done: true,
            })
        }

        fn start_if_needed(&self) -> bool {
            false
        }
    }

    fn test_store(tag: &str) -> (SettingsStore, std::path::PathBuf) {
        let dir = std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .join(format!("audio-{tag}"));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("settings.toml");
        std::fs::write(&file, "[recording]\nmicrophone = true\n").unwrap();
        let store = SettingsStore::open(Some(file), Box::new(Fake));
        (store, dir)
    }

    pub(super) fn open<'a>(
        cx: &'a mut TestAppContext,
        tag: &str,
    ) -> (Entity<Model>, std::path::PathBuf, &'a mut VisualTestContext) {
        let (store, dir) = test_store(tag);
        // Use the prebuilt view so registry and keyboard checks never start.
        let (view, cx) = cx.add_window_view(|window, cx| {
            SettingsWindow::new_hidden(Arc::new(Fake), store, Some(Page::Recording), window, cx)
        });
        cx.simulate_resize(size(px(1000.), px(1400.)));
        let model = cx.read(|cx| view.read(cx).model.clone());
        (model, dir, cx)
    }

    fn frame(cx: &mut VisualTestContext, ms: u64) -> f32 {
        cx.executor().advance_clock(Duration::from_millis(ms));
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
        assert!(
            cx.debug_bounds("setting-recording.system_sound").is_some(),
            "system audio disappeared"
        );
        let track = cx
            .debug_bounds("setting-recording.microphone")
            .expect("microphone disappeared");
        let knob = cx
            .debug_bounds("setting-recording.microphone.knob")
            .expect("knob disappeared");
        f32::from(knob.center().x - track.center().x)
    }

    #[derive(Default)]
    struct PauseLog(std::sync::Mutex<Vec<bool>>);

    impl CoreLink for PauseLog {
        fn send(&self, request: Request) -> Result<Reply, IpcError> {
            let mut commands = self.0.lock().unwrap();
            match request {
                Request::Pause => commands.push(true),
                Request::Resume => commands.push(false),
                _ => {}
            }
            let mut reply = Fake.send(request)?;
            if let Reply::Status { paused, .. } = &mut reply {
                *paused = commands.last().copied().unwrap_or(false);
            }
            Ok(reply)
        }

        fn start_if_needed(&self) -> bool {
            true
        }
    }

    #[gpui::test]
    fn shortcut_changes_reach_core_in_click_order_even_if_resume_runs_first(
        cx: &mut TestAppContext,
    ) {
        let core = Arc::new(PauseLog::default());
        let first = cx.update(|cx| {
            let (_, first) = Pauses::change(core.clone(), true, |c| c.status(), cx);
            let (_, second) = Pauses::change(core.clone(), false, |c| c.settings_status(false), cx);
            cx.background_executor().spawn(second).detach();
            first
        });
        cx.run_until_parked();
        assert!(core.0.lock().unwrap().is_empty());
        cx.update(|cx| cx.background_executor().spawn(first).detach());
        cx.run_until_parked();
        assert_eq!(*core.0.lock().unwrap(), [true, false]);
        assert!(!cx.read(|cx| Pauses::current(cx).pending()));
    }

    #[gpui::test]
    fn settings_can_turn_off_a_home_answer_still_being_written(cx: &mut TestAppContext) {
        use crate::home::OnlineWrite;

        let (store, dir) = test_store("answer");
        let file = dir.join("settings.toml");
        let read = || {
            SettingsStore::open(Some(file.clone()), Box::new(Fake))
                .get()
                .general
                .online
        };
        let home = cx.update(OnlineWrite::begin);
        let model = cx.update(|cx| Model::for_window(Arc::new(Fake), store, cx));
        model.update(cx, |m, cx| m.queue(Model::turn_off(), cx));
        cx.run_until_parked();
        assert_eq!(read(), Online::Ask);
        cx.read(|cx| assert_eq!(model.read(cx).settings().general.online, Online::Off));
        // The older answer reaches disk. Its reply releases the next writer.
        std::fs::write(&file, "[general]\nonline = \"on\"\n").unwrap();
        drop(home);
        cx.run_until_parked();
        assert_eq!(read(), Online::Off);
        assert!(cx.read(|cx| OnlineWrite::pending(cx).is_none()));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn turning_off_audio_does_not_wait_for_a_home_answer(cx: &mut TestAppContext) {
        let (store, dir) = test_store("answer-audio");
        let home = cx.update(crate::home::OnlineWrite::begin);
        let core = Arc::new(Heard::default());
        let model = cx.update(|cx| Model::for_window(core.clone(), store, cx));
        let off = snip_ipc::AudioChoice::now(false);
        model.update(cx, |m, cx| m.queue(Change::Microphone(off), cx));
        cx.run_until_parked();
        let heard = core.0.lock().unwrap().clone();
        assert_eq!(
            heard,
            [snip_ipc::AudioChanges {
                microphone: Some(off),
                system_sound: None
            }]
        );
        assert!(cx.read(|cx| model.read(cx).writing.is_some()));
        drop(home);
        cx.run_until_parked();
        assert!(cx.read(|cx| model.read(cx).writing.is_none()));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn a_write_reply_keeps_later_settings_read_on_activation(cx: &mut TestAppContext) {
        let (store, dir) = test_store("settings-activation");
        let model = cx.new(|_| Model::new(Arc::new(Fake), store));
        model.update(cx, |m, cx| {
            m.held_replies = Some(vec![]);
            m.set(|s| s.screenshots.preview_seconds = 7, cx);
        });
        cx.run_until_parked();
        // The worker has saved the delay. A file edit comes before its reply.
        std::fs::write(
            dir.join("settings.toml"),
            "[general]\nonline = \"off\"\n[screenshots]\npreview_seconds = 7\ncopied_toast = false\n",
        )
        .unwrap();
        model.update(cx, |m, cx| {
            m.reload(cx);
            assert!(!m.settings().screenshots.copied_toast);
            m.held_replies = None;
            let done = m.held_write.take().unwrap();
            m.written(Ok(done), cx);
            assert_eq!(m.settings().general.online, Online::Off);
            assert!(!m.settings().screenshots.copied_toast);
            assert_eq!(m.settings().screenshots.preview_seconds, 7);
        });
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn reopening_settings_keeps_pending_choices_in_order(cx: &mut TestAppContext) {
        let (store, dir) = test_store("reopen");
        let file = dir.join("settings.toml");
        let load = || SettingsStore::open(Some(file.clone()), Box::new(Fake));
        // No worker can answer during this update. The first choice
        // is on its way and the second is waiting behind it.
        let reopened = cx.update(|cx| {
            let first = Model::for_window(Arc::new(Fake), store, cx);
            first.update(cx, |m, cx| {
                m.set(|s| s.screenshots.preview_seconds = 7, cx);
                m.set(|s| s.screenshots.preview_seconds = 10, cx);
            });
            drop(first);
            let reopened = Model::for_window(Arc::new(Fake), load(), cx);
            reopened.update(cx, |m, cx| {
                assert_eq!(m.settings().screenshots.preview_seconds, 10);
                m.set(|s| s.screenshots.preview_seconds = 20, cx);
                assert_eq!(m.queued.len(), 2);
            });
            reopened
        });
        cx.run_until_parked();
        assert_eq!(load().get().screenshots.preview_seconds, 20);
        cx.read(|cx| {
            let model = reopened.read(cx);
            assert!(model.writing.is_none() && model.queued.is_empty());
            assert_eq!(model.settings().screenshots.preview_seconds, 20);
        });
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn a_late_activation_cannot_undo_pause(cx: &mut TestAppContext) {
        let store = SettingsStore::open(None, Box::new(Fake));
        let core = Arc::new(PauseLog::default());
        let model = cx.new(|_| Model::new(core.clone(), store));
        let activation = model.update(cx, |m, cx| {
            let request = m.next_status_request();
            m.set_paused(true, cx);
            request
        });
        cx.run_until_parked();
        assert_eq!(*core.0.lock().unwrap(), [true]);
        model.update(cx, |m, cx| {
            assert_eq!(m.paused, Some(true));
            assert!(m.audio.is_some());
            m.receive_status(activation, Fake.settings_status(false), cx);
            assert_eq!(m.paused, Some(true));
            assert_eq!(m.setup_done, Some(true));
        });
    }

    #[gpui::test]
    fn settings_sees_core_after_a_refresh_during_startup(cx: &mut TestAppContext) {
        use std::sync::atomic::{AtomicBool, Ordering};

        #[derive(Default)]
        struct Starting(AtomicBool);

        impl CoreLink for Starting {
            fn send(&self, request: Request) -> Result<Reply, IpcError> {
                if self.0.load(Ordering::SeqCst) {
                    Fake.send(request)
                } else {
                    Err(IpcError::NoServer)
                }
            }

            fn start_if_needed(&self) -> bool {
                assert!(!self.0.swap(true, Ordering::SeqCst), "started twice");
                true
            }
        }

        let core = Arc::new(Starting::default());
        let store = SettingsStore::open(None, Box::new(Fake));
        let model = cx.new(|_| Model::new(core.clone(), store));
        model.update(cx, |m, cx| {
            m.ask_status(true, cx);
            // An activation or a turn to Recording asks again while the first
            // request waits for Core. Deliver that second answer first.
            let activation = m.next_status_request();
            m.receive_status(activation, None, cx);
            assert!(m.core_down);
        });
        cx.run_until_parked();
        assert!(core.0.load(Ordering::SeqCst));
        cx.read(|cx| {
            let m = model.read(cx);
            assert!(!m.core_down, "still showing Core as offline after startup");
            assert_eq!(m.setup_done, Some(true));
            assert!(m.audio.is_some());
        });

        // With Core already running, a late answer to the first read must
        // still give way to a newer refresh.
        model.update(cx, |m, cx| {
            m.ask_status(true, cx);
            let activation = m.next_status_request();
            m.receive_status(activation, None, cx);
        });
        cx.run_until_parked();
        assert!(cx.read(|cx| model.read(cx).core_down));
    }

    #[gpui::test]
    fn an_older_windows_check_cannot_restore_outdated_warnings(cx: &mut TestAppContext) {
        let store = SettingsStore::open(None, Box::new(Fake));
        let model = cx.new(|_| Model::new(Arc::new(Fake), store));
        model.update(cx, |m, cx| {
            let picker = crate::powertoys::PowerToysKey {
                win: true,
                ctrl: false,
                shift: true,
                alt: false,
                vk: 0x43,
            };
            let older = m.next_windows_request();
            let newer = m.next_windows_request();
            m.receive_windows_status(newer, true, false, None, cx);
            m.receive_windows_status(older, false, true, Some(picker), cx);
            assert_eq!(m.notified, Some(true));
            assert_eq!(m.startup_off, Some(false));
            assert_eq!(m.powertoys_picker, None);
        });
    }

    #[gpui::test]
    fn only_status_shown_on_the_current_page_redraws_it(cx: &mut TestAppContext) {
        let store = SettingsStore::open(None, Box::new(Fake));
        let model = cx.new(|_| Model::new(Arc::new(Fake), store));
        let notified = Rc::new(std::cell::Cell::new(false));
        let seen = Rc::clone(&notified);
        let _watch = cx.update(|cx| cx.observe(&model, move |_, _| seen.set(true)));

        model.update(cx, |m, cx| {
            m.drawn_page.set(Some(Page::Screenshots));
            m.show_status(Fake.status(), cx);
            m.show_windows_status(false, true, None, cx);
        });
        assert!(!notified.get(), "nothing on Screenshots changed");
        model.update(cx, |m, cx| {
            assert_eq!(m.notified, Some(false), "General still needs the answer");
            assert_eq!(m.startup_off, Some(true));
            let mut status = Fake.status().unwrap();
            if let Reply::Status { first_run_done, .. } = &mut status {
                *first_run_done = false;
            }
            m.show_status(Some(status), cx);
        });
        assert!(notified.replace(false), "setup is visible on every page");

        model.update(cx, |m, cx| {
            m.drawn_page.set(Some(Page::General));
            m.show_windows_status(true, true, None, cx);
        });
        assert!(notified.replace(false), "the notification setting changed");

        model.update(cx, |m, cx| {
            m.drawn_page.set(None);
            m.show_windows_status(true, false, None, cx);
        });
        assert!(notified.get(), "the page fading out can still change");
    }

    #[gpui::test]
    fn audio_switches_use_the_file_offline_and_retry_only_deferred_status(cx: &mut TestAppContext) {
        let (model, dir, cx) = open(cx, "fallback");
        model.update(cx, |m, cx| {
            m.recording_page = true;
            m.held_replies = Some(vec![]);
            m.ask_status(false, cx);
        });
        assert!(frame(cx, 0) > 0., "the file supplies the first frame");
        release(&model, cx);
        frame(cx, 0);
        assert!(frame(cx, 400) < 0., "Core overrides the file");
        model.update(cx, |m, cx| m.receive_status(m.audio_request, None, cx));
        frame(cx, 0);
        assert!(frame(cx, 400) > 0., "no answer returns to the file");

        let unknown = |deferred| {
            let mut reply = Fake.status().unwrap();
            if let Reply::Status { audio, .. } = &mut reply {
                *audio = None;
            }
            Some(SettingsStatus { reply, deferred })
        };
        for deferred in [false, true] {
            model.update(cx, |m, cx| {
                m.receive_status(m.audio_request, unknown(deferred), cx)
            });
            assert!(cx.read(|cx| model.read(cx).shown_audio().is_none()));
            cx.run_until_parked();
            cx.executor().advance_clock(Duration::from_secs(1));
            cx.run_until_parked();
            assert_eq!(
                cx.read(|cx| model.read(cx).shown_audio().is_some()),
                deferred
            );
        }
        assert!(frame(cx, 0) < 0.);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Notes the switch clicks it is sent.
    #[derive(Default)]
    struct Heard(std::sync::Mutex<Vec<snip_ipc::AudioChanges>>);

    impl CoreLink for Heard {
        fn send(&self, request: Request) -> Result<Reply, IpcError> {
            if let Request::SettingsStatus(audio) = &request {
                self.0.lock().unwrap().push(*audio);
            }
            Fake.send(request)
        }

        fn start_if_needed(&self) -> bool {
            false
        }
    }

    /// While an earlier change is still being written Core hears at once what was turned off,
    /// not what was turned on.
    #[gpui::test]
    fn a_switch_turned_off_does_not_wait_for_an_earlier_write(cx: &mut TestAppContext) {
        let (model, dir, cx) = open(cx, "ahead");
        let core = Arc::new(Heard::default());
        let off = snip_ipc::AudioChoice::now(false);
        model.update(cx, |m, cx| {
            m.core = core.clone();
            m.writing = Some(vec![]);
            m.queue(Change::SystemSound(snip_ipc::AudioChoice::now(true)), cx);
            m.queue(Change::Microphone(off), cx);
        });
        cx.run_until_parked();
        let heard = core.0.lock().unwrap().clone();
        let expected = snip_ipc::AudioChanges {
            microphone: Some(off),
            system_sound: None,
        };
        assert_eq!(heard, [expected]);
        cx.read(|cx| assert_eq!(model.read(cx).queued.len(), 2, "written after it"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn audio_switches_refresh_after_a_write_overlaps_activation(cx: &mut TestAppContext) {
        let (model, dir, cx) = open(cx, "overlap");
        model.update(cx, |m, cx| {
            m.queue(Change::SystemSound(snip_ipc::AudioChoice::now(false)), cx);
            // The click's reply says off, but an activation now sees Core with sound on.
            m.ask_status(false, cx);
            assert!(!m.shown_audio().unwrap().system_sound);
        });
        cx.run_until_parked();
        assert!(cx.read(|cx| model.read(cx).shown_audio().unwrap().system_sound));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn audio_switches_stay_put_through_activation(cx: &mut TestAppContext) {
        let (model, dir, cx) = open(cx, "activate");
        model.update(cx, |m, cx| m.ask_status(false, cx));
        frame(cx, 0);
        let before = frame(cx, 400);
        assert!(before < 0.);
        model.update(cx, |m, cx| {
            m.held_replies = Some(vec![]);
            m.reload(cx);
            m.ask_status(false, cx);
        });
        for _ in 0..8 {
            assert_eq!(frame(cx, 16), before);
        }
        release(&model, cx);
        assert_eq!(frame(cx, 16), before);
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn release(model: &Entity<Model>, cx: &mut VisualTestContext) {
        model.update(cx, |m, cx| {
            let held = m.held_replies.take().unwrap();
            if let Some(done) = m.held_write.take() {
                m.written(Ok(done), cx);
                return;
            }
            assert_eq!(held.len(), 1);
            for (id, reply) in held {
                m.receive_status(id, reply, cx);
            }
        });
    }

    #[gpui::test]
    fn windows_switches_open_with_on_general(cx: &mut TestAppContext) {
        use gpui::{KeyUpEvent, Keystroke};
        use snip_ipc::OpenWithState;
        use std::sync::atomic::{AtomicBool, Ordering};
        struct Explorer(Arc<AtomicBool>);
        impl CoreLink for Explorer {
            fn send(&self, request: Request) -> Result<Reply, IpcError> {
                if let Request::OpenWithStatus { retry } = request {
                    let applied = retry && self.0.load(Ordering::Relaxed);
                    let state = if applied {
                        OpenWithState::On
                    } else {
                        OpenWithState::Failed
                    };
                    return Ok(Reply::OpenWith { state });
                }
                Fake.send(request)
            }
            fn start_if_needed(&self) -> bool {
                true
            }
        }
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("open-with-card-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = SettingsStore::open(Some(dir.join("settings.toml")), Box::new(Fake));
        cx.update(|cx| {
            crate::app::init_keyboard(cx);
            cx.set_reduce_motion(true);
        });
        let allowed = Arc::new(AtomicBool::new(false));
        let (view, cx) = cx.add_window_view(|window, cx| {
            SettingsWindow::new_hidden(
                Arc::new(Explorer(allowed.clone())),
                store,
                Some(Page::General),
                window,
                cx,
            )
        });
        let model = cx.read(|cx| view.read(cx).model.clone());
        let draw = |cx: &mut VisualTestContext| {
            cx.executor().advance_clock(Duration::from_millis(400));
            cx.run_until_parked();
            cx.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            });
        };
        for dark in [false, true] {
            cx.update(|_, cx| {
                crate::theme::apply(crate::theme::Theme::standard(dark, [0, 95, 184]), cx)
            });
            for width in [720., 1000.] {
                cx.simulate_resize(size(px(width), px(1150.)));
                draw(cx);
                let mut previous = px(0.);
                for key in [
                    "setting-general.start_at_sign_in",
                    "setting-general.tray_icon",
                    "setting-general.open_with",
                    "setting-screenshots.preview",
                ] {
                    let at = cx.debug_bounds(key).expect(key).center();
                    assert!(at.y > previous && at.x < px(width), "{key}: {at:?}");
                    previous = at.y;
                }
            }
        }
        model.update(cx, |m, _| {
            m.open_with = Some(OpenWithState::Failed);
            m.writing = Some(vec![Model::turn_off()]);
            assert!(general::open_with_line(m).1);
            m.store
                .show(&Change::Other(Arc::new(|s| s.general.open_with = true)));
            assert!(general::open_with_line(m).0.starts_with("Saving"));
            m.store.settle(None, &[]);
            m.writing = None;
            m.open_with = None;
        });
        let click = |key: &'static str, cx: &mut VisualTestContext| {
            let at = cx.debug_bounds(key).expect(key).center();
            cx.simulate_click(at, Modifiers::default());
            draw(cx);
        };
        click("setting-general.open_with", cx);
        assert!(cx.read(|cx| model.read(cx).settings().general.open_with));
        let status = |cx: &mut VisualTestContext| cx.read(|cx| model.read(cx).open_with);
        assert_eq!(status(cx), Some(OpenWithState::Failed));
        allowed.store(true, Ordering::Relaxed);
        click("setting-general.open_with.retry", cx);
        assert_eq!(status(cx), Some(OpenWithState::On));
        assert!(cx.debug_bounds("setting-general.open_with.retry").is_none());
        for enabled in [false, true] {
            click("setting-general.open_with", cx);
            let text = std::fs::read_to_string(dir.join("settings.toml")).unwrap();
            assert!(text.contains(&format!("open_with = {enabled}")), "{text}");
        }
        let before = cx.read(|cx| model.read(cx).open_with_request);
        click("setting-general.tray_icon", cx);
        assert_eq!(cx.read(|cx| model.read(cx).open_with_request), before);
        cx.simulate_keystrokes("tab");
        draw(cx);
        let space = Keystroke::parse("space").unwrap();
        cx.simulate_event(KeyDownEvent {
            keystroke: space.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        cx.simulate_event(KeyUpEvent { keystroke: space });
        draw(cx);
        assert!(!cx.read(|cx| model.read(cx).settings().general.open_with));

        // Retry bypasses the switch click. The old Off reply has already arrived.
        model.update(cx, |m, cx| {
            let on = Change::Other(Arc::new(|s| s.general.open_with = true));
            m.not_written(&unknown_folder(), Some(vec![on]));
            m.open_with = Some(OpenWithState::Off);
            m.retry_write(cx);
        });
        draw(cx);
        assert!(cx.read(|cx| model.read(cx).store.saved().general.open_with));
        assert_eq!(status(cx), Some(OpenWithState::On));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn audio_switches_animate_the_click_then_the_slow_reply(cx: &mut TestAppContext) {
        let (model, dir, cx) = open(cx, "click");
        model.update(cx, |m, cx| m.ask_status(false, cx));
        frame(cx, 0);
        let off = frame(cx, 400);
        assert!(off < 0.);
        model.update(cx, |m, _| m.held_replies = Some(vec![]));
        let at = cx
            .debug_bounds("setting-recording.microphone")
            .unwrap()
            .center();
        cx.simulate_click(at, Modifiers::default());
        frame(cx, 0);
        let moving = frame(cx, 16);
        let pending = cx.read(|cx| audio_changes(model.read(cx).writing.iter().flatten()));
        assert!(pending.microphone.unwrap().value);
        let mut on = moving;
        for _ in 0..16 {
            on = frame(cx, 16);
        }
        assert!(
            off < moving && moving < on && on > 0.,
            "{off} -> {moving} -> {on}"
        );
        release(&model, cx);
        frame(cx, 0);
        let back = frame(cx, 16);
        assert!(off < back && back < on);
        assert!(frame(cx, 400) < 0.);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(test)]
mod hero_tests {
    use snip_settings::Settings;

    use super::general::{GeneralState, hero_state};
    use super::recording::recording_hero;
    use super::screenshots::{AUTO_SAVE_OFF, screenshots_hero};
    use super::shortcuts::key_hero;
    use super::text::Languages;
    use crate::widgets::card::HeroState;

    /// Every page maps its own state onto the one `HeroState`, and says Off in words only
    /// where the title and the line don't already.
    #[test]
    fn each_page_maps_its_state_to_a_hero_state() {
        // General: connecting keeps the last known state.
        assert_eq!(hero_state(GeneralState::Running), Some(HeroState::Active));
        assert_eq!(hero_state(GeneralState::Paused), Some(HeroState::Paused));
        assert_eq!(hero_state(GeneralState::Down), Some(HeroState::Attention));
        assert_eq!(hero_state(GeneralState::Connecting), None);

        // Screenshots and Recording: auto-save off is said at the start of the line.
        let mut s = Settings::default();
        s.screenshots.auto_save = true;
        assert_eq!(screenshots_hero(&s), (HeroState::Active, None));
        s.screenshots.auto_save = false;
        assert_eq!(screenshots_hero(&s), (HeroState::Off, Some(AUTO_SAVE_OFF)));

        s.recording.enabled = true;
        s.recording.auto_save = true;
        assert_eq!(recording_hero(&s), (HeroState::Active, None));
        s.recording.auto_save = false;
        s.recording.game_mode = true;
        s.recording.game_always_save = true;
        assert_eq!(recording_hero(&s), (HeroState::Active, None));
        s.recording.game_always_save = false;
        assert_eq!(recording_hero(&s), (HeroState::Off, Some(AUTO_SAVE_OFF)));
        s.recording.enabled = false;
        assert_eq!(
            recording_hero(&s),
            (HeroState::Off, Some("Screen recording is off"))
        );

        // Text recognition: the title says on or off.
        let langs = ["en-GB".to_owned()];
        assert_eq!(Languages::Loading.hero(true), HeroState::Active);
        assert_eq!(Languages::loaded(&langs).hero(true), HeroState::Active);
        assert_eq!(Languages::loaded(&[]).hero(true), HeroState::Attention);
        assert_eq!(Languages::loaded(&[]).hero(false), HeroState::Off);

        // Shortcuts: (core down, take on, setup done, key failed, paused, hook alive).
        let on = Some(true);
        assert_eq!(
            key_hero(false, true, on, false, Some(false), on),
            Some(HeroState::Active)
        );
        assert_eq!(
            key_hero(false, true, on, false, Some(true), on),
            Some(HeroState::Paused)
        );
        assert_eq!(
            key_hero(false, false, on, false, Some(false), on),
            Some(HeroState::Off)
        );
        assert_eq!(
            key_hero(false, true, Some(false), false, Some(false), on),
            Some(HeroState::Off)
        );
        for (down, failed, hook) in [
            (true, false, on),
            (false, true, on),
            (false, false, Some(false)),
        ] {
            assert_eq!(
                key_hero(down, true, on, failed, Some(false), hook),
                Some(HeroState::Attention)
            );
        }
        assert_eq!(key_hero(false, true, on, false, None, None), None);
    }
}
