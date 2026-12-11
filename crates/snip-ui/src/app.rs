//! The GPUI application: one window per [`Kind`] (Home and Settings share the main one), Mica
//! behind each, the theme following
//! Windows, and the program kept warm a while after its last window (see the crate's
//! documentation).
//!
//! With no window open the program is idle: it has let the GPU go (GPUI's headless mode:
//! no Direct3D devices, no vsync thread) and counts down to its end. A window asked for
//! meanwhile stops the count, takes the GPU back, reads Windows' look again and opens; each
//! window reads the settings file as it opens. `warm` (Core's tray menu opened) takes the
//! GPU back ahead of the window, and `cool` (the menu closed) or [`WARM_LINGER`] lets it go
//! again if none came: GPUI 0.3.15 runs its vsync thread (a wake per vblank) whenever it
//! holds the GPU, so the GPU is held for no window only while the menu shows.
//!
//! A new window stays cloaked until its first frame has been presented, then comes on the
//! screen with Windows' open animation over that frame: no empty Mica window is ever seen
//! (`SNIP_UI_SHOW_EARLY=1` shows it at once, as before 2026-12-11). It is hidden and
//! uncloaked, and shown one compositor pass later, once DWM has taken the uncloak in: shown
//! at once, it came on the screen without the animation (`SNIP_UI_REVEAL_WAIT=0` does that
//! again, for an A/B).

use std::cell::Cell;
use std::collections::HashMap;
use std::io::Write as _;
use std::rc::Rc;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use async_channel::{Sender, unbounded};
use gpui::{
    AnyView, App, AppContext as _, AsyncWindowContext, Bounds, Context, Global,
    GraphicalEnvironment, IntoElement, ParentElement as _, QuitMode, Render, Styled as _, Task,
    TitlebarOptions, WeakEntity, Window, WindowBackgroundAppearance, WindowBounds, WindowHandle,
    WindowOptions, WindowingRequest, div, px, size,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use snip_win::{ColourWatch, InstanceGuard};
use tracing::warn;

use crate::client::{CoreClient, SettingsRead, SettingsStore};
use crate::first_run::FirstRunPage;
use crate::main_window::{self, MainWindow};
use crate::measure;
use crate::theme::{self, Theme, theme_from_system};
use crate::{Ask, Kind, Open, parse_ask};
use snip_ipc::Reply;
use snip_settings::Settings;

/// How long the program stays, idle, once its last window has closed.
pub const LINGER: Duration = Duration::from_secs(3 * 60);
/// How long a copy started with `warm` waits for its first window.
pub const WARM_LINGER: Duration = Duration::from_secs(15);
/// How long a new window held back for its first frame waits for it at most before it
/// comes on the screen anyway (a frame that never comes must not leave it invisible).
const FIRST_FRAME_WAIT: Duration = Duration::from_millis(250);
/// How long such a window, hidden and uncloaked, waits at most for DWM's compositor pass
/// before it is shown (a pass comes 4 to 17 ms later; one that does not come, nothing else
/// changing on the screen, must not leave it hidden): two refreshes at 60 Hz.
const SETTLE_CAP: Duration = Duration::from_millis(34);
/// The variable that replaces [`LINGER`], in milliseconds.
const LINGER_VAR: &str = "SNIP_UI_LINGER_MS";

/// What reaches GPUI's thread from other threads.
enum Event {
    /// A later launch (or Core) asked for something.
    Ask(Ask),
    /// Windows' colours changed.
    Colours,
}

/// The open windows, by kind, the theme they show, and the program's idle state.
struct State {
    windows: HashMap<Kind, Opened>,
    theme: Theme,
    /// Shared Core pipe client resolved once on the read-ahead thread.
    core: Arc<CoreClient>,
    /// How long the program stays once its last window has closed.
    linger: Duration,
    /// Whether the platform holds the GPU, as snip last asked (GPUI's test platform cannot
    /// switch, so this is snip's own record).
    windowed: bool,
    /// `warm` takes the GPU ahead of a window (off with `SNIP_UI_WARM_HEADLESS=1`).
    warm_ahead: bool,
    /// Lets the GPU taken by a `warm` go after [`WARM_LINGER`] if no window came; dropping it
    /// stops it.
    cooling: Option<Task<()>>,
    /// The count to the program's end while no window is open; dropping it stops it.
    idle: Option<Task<()>>,
    /// The count ran out: the program is ending.
    ending: bool,
    /// Waiting for a newly opened main window's initial `core.status()` reply to decide
    /// whether to show Welcome (avoids issuing a duplicate `Request::Status` pipe call).
    check_welcome_on_status: bool,
    /// True once [`ColourWatch`] is running and delivering colour/theme changes via
    /// [`Event::Colours`], so window activation can skip synchronous WinRT `UISettings` calls.
    colour_watch_alive: bool,
}

impl Global for State {}

/// Lightweight window root: sets Segoe UI Variable (`FONT_TEXT`) and hosts the window's view
/// directly without unused dialog/sheet/notification wrapper layers.
struct WindowShell(AnyView);

impl Render for WindowShell {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .font_family(theme::FONT_TEXT)
            .child(self.0.clone())
    }
}

/// A window that was opened. Its handle stops working once the window has closed.
struct Opened {
    handle: WindowHandle<WindowShell>,
    /// The main window's content, which turns to the view a later ask wants.
    main: Option<WeakEntity<MainWindow>>,
    /// The window is on the screen: false while it is held back for its first frame
    /// ([`reveal_after_first_frame`]), which brings it forward itself.
    shown: Rc<Cell<bool>>,
}

/// What [`read_ahead`] reads.
struct Reads {
    theme: Theme,
    core: Arc<CoreClient>,
    settings: Option<SettingsRead>,
}

/// Windows' look and the settings file, read on a thread of their own while GPUI starts.
pub struct ReadAhead(Option<JoinHandle<Reads>>);

/// Starts reading Windows' look (its first WinRT call takes a few milliseconds) and, when
/// `ask` opens a window, the settings file, off the UI thread, so the reads overlap GPUI's
/// own start. Call once this copy holds the single instance, before [`run`].
pub fn read_ahead(ask: Ask) -> ReadAhead {
    let settings = matches!(ask, Ask::Open(_));
    let thread = std::thread::Builder::new()
        .name("snip-ui-reads".into())
        .spawn(move || {
            // UISettings on a thread of snip's own, in an apartment of its own.
            let theme = snip_win::with_mta(theme_from_system);
            measure::stamp("theme_read");
            let core = Arc::new(CoreClient::new());
            let settings = settings.then(|| {
                let read = SettingsStore::read_ahead();
                measure::stamp("settings_read");
                read
            });
            Reads {
                theme,
                core,
                settings,
            }
        });
    if thread.is_err() {
        warn!("start: no reading thread; reading on the UI thread");
    }
    ReadAhead(thread.ok())
}

impl ReadAhead {
    /// The reads, waited for; read here when the thread could not.
    fn join(self) -> Reads {
        self.0.and_then(|t| t.join().ok()).unwrap_or_else(|| Reads {
            theme: theme_from_system(),
            core: Arc::new(CoreClient::new()),
            settings: None,
        })
    }
}

/// Installs standard Windows `Tab` / `Shift+Tab` keyboard focus traversal across all windows
/// of `cx` without pulling in a third-party root/component framework.
pub fn init_keyboard(cx: &mut App) {
    cx.observe_keystrokes(|event, window, cx| {
        if event.action.is_some() || event.keystroke.key != "tab" {
            return;
        }
        let m = event.keystroke.modifiers;
        if m.control || m.alt || m.platform || m.function {
            return;
        }
        if m.shift {
            window.focus_prev(cx);
        } else {
            window.focus_next(cx);
        }
    })
    .detach();
}

/// Runs the application, opening the window `ask` asks for first (none for `warm`), until
/// it has stayed idle long enough. Later launches' words arrive through `guard`; `ahead`
/// holds the reads [`read_ahead`] started.
pub fn run(ask: Ask, ahead: ReadAhead, guard: &InstanceGuard) {
    let (tx, rx) = unbounded::<Event>();
    let launches = tx.clone();
    guard.on_args(move |args| match parse_ask(&args) {
        Ok(ask) => {
            if matches!(ask, Ask::Open(_)) {
                measure::begin_warm();
            }
            let _ = launches.try_send(Event::Ask(ask));
        }
        Err(e) => warn!("a later launch: {e}"),
    });
    let measure = measure::close_after();
    let linger = linger_from_env();
    measure::stamp("app_start");
    let app = gpui_platform::application();
    // A warm start (the tray menu opened) makes the GPU's device now, so the click that
    // follows within WARM_LINGER opens its window without making one; it is let go once a
    // window has opened and closed, at `cool`, or the program ends with the count.
    // `SNIP_UI_WARM_HEADLESS=1` starts headless as before, for an A/B of the open.
    let warm_ahead = !warm_starts_headless();
    let headless = match ask {
        Ask::Open(_) => false,
        Ask::Warm => !warm_ahead,
        // Not started for (`main` ends first); nothing to hold the GPU for.
        Ask::Cool => true,
    };
    let app = if headless {
        app.with_windowing(WindowingRequest::Headless)
    } else {
        app
    };
    app.run(move |cx: &mut App| {
        measure::stamp("app_ready");
        init_keyboard(cx);
        crate::widgets::motion::apply_system_reduce_motion(cx);
        let reads = ahead.join();
        theme::apply(reads.theme, cx);
        measure::stamp("theme_applied");
        install(reads.theme, reads.core, linger, !headless, warm_ahead, cx);
        // The colour watch starts off this thread, so the first window does not wait for
        // it (its first start takes a few milliseconds). As before, a change between the
        // theme's read and the watch's start is seen only at the next one (dark and light
        // mode also through GPUI).
        let watch = cx.background_spawn(async move { watch_colours(tx) });
        match ask {
            Ask::Open(open) => show(open, measure, reads.settings, cx),
            // The GPU stays for the count: the window it is warm for may come any moment.
            Ask::Warm | Ask::Cool => count_down(WARM_LINGER, cx),
        }
        cx.spawn(async move |cx| {
            // Kept, and so watching, for as long as the program runs.
            let _watch = watch.await;
            if _watch.is_some() {
                cx.update(|cx| {
                    cx.global_mut::<State>().colour_watch_alive = true;
                });
            }
            while let Ok(event) = rx.recv().await {
                match event {
                    Event::Ask(ask) => {
                        let Some((open, attach)) = cx.update(|cx| take_ask(ask, cx)) else {
                            continue;
                        };
                        let settings = if let Some(attach) = attach {
                            let read = cx.background_executor().spawn(async {
                                let read = SettingsStore::read_ahead();
                                measure::stamp("settings_read");
                                read
                            });
                            if let Err(e) = attach.await {
                                warn!("window: cannot take the GPU back: {e:#}");
                            }
                            measure::stamp("gpu_attached");
                            Some(read.await)
                        } else {
                            None
                        };
                        cx.update(|cx| show(open, measure, settings, cx));
                    }
                    Event::Colours => cx.update(|cx| {
                        follow_theme(cx);
                        crate::widgets::motion::apply_system_reduce_motion(cx);
                        crate::widgets::tooltip::refresh_tip_delay();
                    }),
                }
            }
        })
        .detach();
    });
}

/// `SNIP_UI_WARM_HEADLESS=1`: a warm start waits headless for its first window, which then
/// makes the GPU's device after the click (the behaviour before 2026-12-10).
fn warm_starts_headless() -> bool {
    std::env::var("SNIP_UI_WARM_HEADLESS").is_ok_and(|v| v.trim() == "1")
}

/// `SNIP_UI_SHOW_EARLY=1`: a new window comes on the screen as it is made, before its first
/// frame (the behaviour before 2026-12-11), for an A/B of the open.
fn shows_early() -> bool {
    std::env::var("SNIP_UI_SHOW_EARLY").is_ok_and(|v| v.trim() == "1")
}

/// `SNIP_UI_REVEAL_WAIT=0`: a window held back for its first frame is shown right after its
/// uncloak, without waiting for DWM to take it in (the open of 2026-12-11, no animation), for
/// an A/B of the open animation.
fn reveal_waits() -> bool {
    std::env::var("SNIP_UI_REVEAL_WAIT").map_or(true, |v| v.trim() != "0")
}

/// `SNIP_UI_LINGER_MS`, else [`LINGER`].
fn linger_from_env() -> Duration {
    std::env::var(LINGER_VAR)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .map_or(LINGER, Duration::from_millis)
}

/// Sets up the program's state with `theme` applied, staying `linger` once its last window
/// has closed; `windowed` when the platform started with the GPU, `warm_ahead` when `warm`
/// takes it ahead of a window. The program ends only by [`end_if_idle`].
fn install(
    theme: Theme,
    core: Arc<CoreClient>,
    linger: Duration,
    windowed: bool,
    warm_ahead: bool,
    cx: &mut App,
) {
    cx.set_quit_mode(QuitMode::Explicit);
    cx.set_global(State {
        windows: HashMap::new(),
        theme,
        core,
        linger,
        windowed,
        warm_ahead,
        cooling: None,
        idle: None,
        ending: false,
        check_welcome_on_status: false,
        colour_watch_alive: false,
    });
    cx.on_window_closed(|cx, closed_id| {
        cx.global_mut::<State>()
            .windows
            .retain(|_, opened| opened.handle.window_id() != closed_id);
        if cx.windows().is_empty() {
            let linger = cx.global::<State>().linger;
            // Once the window is gone entirely, its GPU resources with it.
            cx.defer(move |cx| go_idle(linger, cx));
        }
    })
    .detach();
}

/// No window is open: lets the GPU go and ends the program `after` this, unless a window is
/// asked for meanwhile ([`wake`]).
fn go_idle(after: Duration, cx: &mut App) {
    if !cx.windows().is_empty() || cx.global::<State>().ending {
        return;
    }
    cx.global_mut::<State>().cooling = None;
    let_gpu_go(cx);
    count_down(after, cx);
}

/// Lets the GPU go (its device and GPUI's vsync thread) if the platform holds it and no
/// window is open; the idle count is left as it is.
fn let_gpu_go(cx: &mut App) {
    if !cx.windows().is_empty() {
        return;
    }
    if std::mem::take(&mut cx.global_mut::<State>().windowed) {
        let release = cx.request_windowing(WindowingRequest::Headless);
        cx.foreground_executor()
            .spawn(async move {
                if let Err(e) = release.await {
                    warn!("idle: the GPU is kept: {e:#}");
                }
            })
            .detach();
    }
}

/// `warm` to the running program (Core's tray menu opened, Open Facet and Settings a click
/// away): an idle program takes the GPU back now, so the window that may follow opens
/// without making the device after the click. Without a window the GPU goes again at
/// `cool` ([`let_gpu_go`]) or after [`WARM_LINGER`]; the idle count goes on as it was.
fn warm(cx: &mut App) {
    let state = cx.global::<State>();
    if !state.warm_ahead || state.ending || !cx.windows().is_empty() {
        return;
    }
    if !std::mem::replace(&mut cx.global_mut::<State>().windowed, true) {
        // As [`wake`] would, which finds the GPU held then and reads nothing.
        read_look_again(cx);
        let attach =
            cx.request_windowing(WindowingRequest::Windowed(GraphicalEnvironment::detect()));
        cx.foreground_executor()
            .spawn(async move {
                if let Err(e) = attach.await {
                    warn!("warm: cannot take the GPU: {e:#}");
                }
            })
            .detach();
    }
    let cooling = cx.spawn(async move |cx| {
        cx.background_executor().timer(WARM_LINGER).await;
        cx.update(let_gpu_go);
    });
    cx.global_mut::<State>().cooling = Some(cooling);
}

/// Ends the program `after` this unless a window is asked for meanwhile ([`wake`]); the GPU
/// is left as it is.
fn count_down(after: Duration, cx: &mut App) {
    if !cx.windows().is_empty() || cx.global::<State>().ending {
        return;
    }
    let count = cx.spawn(async move |cx| {
        cx.background_executor().timer(after).await;
        cx.update(end_if_idle);
    });
    cx.global_mut::<State>().idle = Some(count);
}

/// The idle count ran out: the program ends, unless a window opened meanwhile.
fn end_if_idle(cx: &mut App) {
    if cx.windows().is_empty() {
        cx.global_mut::<State>().ending = true;
        cx.quit();
    }
}

/// What a later launch's `ask` does at once: `warm` takes the GPU ahead ([`warm`]), `cool`
/// lets a GPU held for no window go ([`let_gpu_go`]), a window [`wake`]s the program. The
/// window to open, and the GPU request to wait for before it opens.
fn take_ask(ask: Ask, cx: &mut App) -> Option<(Open, Option<Task<gpui::Result<()>>>)> {
    match ask {
        Ask::Warm => {
            warm(cx);
            None
        }
        Ask::Cool => {
            cx.global_mut::<State>().cooling = None;
            let_gpu_go(cx);
            None
        }
        Ask::Open(open) => Some((open, wake(cx))),
    }
}

/// A window was asked for: the idle count stops, and an idle program reads Windows' look
/// again and asks for the GPU back (the task to wait for before the window opens).
fn wake(cx: &mut App) -> Option<Task<gpui::Result<()>>> {
    let state = cx.global_mut::<State>();
    state.idle = None;
    // The GPU stays for the window; it goes once the last window has closed.
    state.cooling = None;
    if std::mem::replace(&mut state.windowed, true) {
        return None;
    }
    read_look_again(cx);
    Some(cx.request_windowing(WindowingRequest::Windowed(GraphicalEnvironment::detect())))
}

/// An idle program takes the GPU back: Windows' look, "Animation effects" and the tooltip
/// delay are read again for the window to come.
fn read_look_again(cx: &mut App) {
    follow_theme_on_activate(cx);
    crate::widgets::motion::apply_system_reduce_motion(cx);
    crate::widgets::tooltip::refresh_tip_delay();
}

/// Watches Windows' colours, each change sent as [`Event::Colours`]. `None` when it cannot:
/// each window then still follows dark and light mode through GPUI.
fn watch_colours(tx: Sender<Event>) -> Option<ColourWatch> {
    match ColourWatch::start(move || {
        let _ = tx.try_send(Event::Colours);
    }) {
        Ok(watch) => Some(watch),
        Err(e) => {
            warn!("theme: cannot watch Windows' colours: {e}");
            None
        }
    }
}

/// The window backdrop for `theme`: opaque in Windows High Contrast mode, Mica Alt
/// (`DWMSBT_TABBEDWINDOW`) otherwise for richer wallpaper tint and crisp 3-plane depth.
pub(crate) fn window_backdrop(theme: Theme) -> WindowBackgroundAppearance {
    if theme.high_contrast.is_some() {
        WindowBackgroundAppearance::Opaque
    } else {
        WindowBackgroundAppearance::MicaAltBackdrop
    }
}

/// Applies `now` if it differs from the current theme, updating every open window's
/// backdrop (Mica <-> Opaque) when High Contrast toggles.
fn apply_theme(now: Theme, cx: &mut App) {
    let prev = cx.global::<State>().theme;
    if prev == now {
        return;
    }
    cx.global_mut::<State>().theme = now;
    theme::apply(now, cx);
    if prev.high_contrast.is_some() != now.high_contrast.is_some() {
        let backdrop = window_backdrop(now);
        for window in cx.windows() {
            let _ = window.update(cx, |_, window, _| {
                window.set_background_appearance(backdrop);
            });
        }
    }
}

/// Reads Windows' theme again and applies it if it changed, updating every open window's
/// backdrop (Mica <-> Opaque) when High Contrast toggles.
fn follow_theme(cx: &mut App) {
    apply_theme(theme_from_system(), cx);
}

/// Refreshes High Contrast state via lightweight Win32 queries when [`ColourWatch`] is already
/// delivering dark/light and accent changes; falls back to full [`follow_theme`] when the
/// watch is not active.
fn follow_theme_on_activate(cx: &mut App) {
    if !cx.global::<State>().colour_watch_alive {
        follow_theme(cx);
        return;
    }
    let mut now = cx.global::<State>().theme;
    now.high_contrast = snip_win::high_contrast_colors();
    apply_theme(now, cx);
}

/// Brings the window `open` asks for forward (the main window turned to Home or Settings),
/// or opens it (with the settings read ahead, if given, else read now).
fn show(open: Open, measure: Option<Duration>, settings: Option<SettingsRead>, cx: &mut App) {
    let kind = open.kind();
    let wants_welcome_check = matches!(open, Open::Home | Open::Settings(_));
    if bring_forward(open, cx) {
        if wants_welcome_check {
            welcome_if_setup_due(cx);
        }
        return;
    }
    match open_window(open, measure, settings, cx) {
        Ok(opened) => {
            // A cold start's window comes forward by itself; a running program's needs the
            // right its asker handed over (`AllowSetForegroundWindow`), used here. Nothing
            // happens to a window that is in front already. A window held back for its
            // first frame does this as it comes on the screen.
            if opened.shown.get() {
                let _ = opened.handle.update(cx, |_, window, _| {
                    if let Some(hwnd) = hwnd(window) {
                        snip_win::bring_to_front(hwnd);
                    }
                });
            }
            let state = cx.global_mut::<State>();
            state.windows.insert(kind, opened);
            if wants_welcome_check {
                // The new Home or Settings view immediately asks Core for its status; reuse
                // that reply via `note_setup_status` instead of issuing a second pipe call.
                state.check_welcome_on_status = true;
            }
        }
        Err(e) => {
            warn!("window: cannot open {kind:?}: {e}");
            let linger = cx.global::<State>().linger;
            go_idle(linger, cx);
        }
    }
}

/// Opens the Welcome page in front of the main window when Core says first run isn't done:
/// Facet takes no key until then, so opening Facet brings the page back rather than
/// waiting silently. Core's state is asked off the UI thread; a Core that doesn't answer
/// opens the page itself as it starts (Home and Settings start it).
fn welcome_if_setup_due(cx: &mut App) {
    let core = Arc::clone(&cx.global::<State>().core);
    cx.spawn(async move |cx| {
        let due = cx
            .background_executor()
            .spawn(async move { setup_due(core.status()) })
            .await;
        if due {
            cx.update(|cx| {
                if !cx.global::<State>().ending && !cx.windows().is_empty() {
                    show(Open::FirstRun, None, None, cx);
                }
            });
        }
    })
    .detach();
}

/// Whether Core's `status` says first run isn't done.
pub(crate) fn setup_due(status: Option<Reply>) -> bool {
    matches!(
        status,
        Some(Reply::Status {
            first_run_done: false,
            ..
        })
    )
}

/// Consumes the pending initial-open Welcome check using the `first_run_done` flag from
/// Home's or Settings' startup `Reply::Status`, avoiding a redundant `core.status()` pipe call.
pub(crate) fn note_setup_status(first_run_done: bool, cx: &mut App) {
    if !cx.has_global::<State>() {
        return;
    }
    let state = cx.global_mut::<State>();
    if !std::mem::take(&mut state.check_welcome_on_status) {
        return;
    }
    if !first_run_done && !state.ending && !cx.windows().is_empty() {
        cx.defer(|cx| show(Open::FirstRun, None, None, cx));
    }
}

/// Opens the Welcome page, or brings it forward: Home's and Settings' "Finish setup". Views
/// made without the program around them (tests) open nothing.
pub(crate) fn open_welcome(cx: &mut App) {
    if cx.has_global::<State>() {
        cx.defer(|cx| show(Open::FirstRun, None, None, cx));
    }
}

/// Brings the window `open` asks for forward, turned to the view it asks for, if it is
/// open; false when it is not.
fn bring_forward(open: Open, cx: &mut App) -> bool {
    let known = cx
        .global::<State>()
        .windows
        .get(&open.kind())
        .map(|o| (o.handle, o.main.clone(), o.shown.get()));
    let Some((handle, main, shown)) = known else {
        return false;
    };
    handle
        .update(cx, |_, window, cx| {
            // A window still held back for its first frame comes forward as it shows.
            if shown && let Some(hwnd) = hwnd(window) {
                snip_win::bring_to_front(hwnd);
            }
            if let Some(main) = main {
                let _ = main.update(cx, |m, cx| m.go(open, window, cx));
            }
        })
        .is_ok()
}

/// The window's size in DIPs, and whether the user may resize it; `store` sizes the
/// Welcome page.
fn layout(open: Open, store: Option<&SettingsStore>) -> (f32, f32, bool) {
    match open {
        // The view's own size; the main window may be resized (as Snipping Tool's).
        Open::Home | Open::Settings(_) => {
            let size = main_window::View::of(open).design_size();
            (f32::from(size.width), f32::from(size.height), true)
        }
        // Fits its page: one row taller while recording offers its key.
        Open::FirstRun => (
            660.0,
            store.map_or(crate::first_run::window_height(&Settings::default()), |s| {
                crate::first_run::window_height(s.get())
            }),
            false,
        ),
    }
}

fn open_window(
    open: Open,
    measure: Option<Duration>,
    settings: Option<SettingsRead>,
    cx: &mut App,
) -> Result<Opened, String> {
    // Each window reads the settings file as it opens (Core may have changed it while the
    // program was idle), reusing a read started ahead (cold start or wake from idle) when given.
    let core = Arc::clone(&cx.global::<State>().core);
    let mut store = Some(settings.map_or_else(
        || SettingsStore::load_with(Box::new((*core).clone())),
        |ahead| SettingsStore::from_read_with(ahead, Box::new((*core).clone())),
    ));
    // The Welcome page's settings, read once: they size its window and fill it.
    let (width, height, resizable) = layout(open, store.as_ref());
    let bounds = Bounds::centered(None, size(px(width), px(height)), cx);
    let mut main = None;
    let backdrop = window_backdrop(cx.global::<State>().theme);
    // The window comes on the screen cloaked and inactive, and is shown and activated once
    // its first frame is presented ([`reveal_after_first_frame`]); early, as it is made.
    let early = shows_early();
    let shown = Rc::new(Cell::new(true));
    let handle = cx
        .open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some(open.title().into()),
                    appears_transparent: crate::widgets::title_bar::NATIVE_CAPTION,
                    ..Default::default()
                }),
                // Held back, the window takes the foreground as it shows; activated now, it
                // would lose it again to the hide that replays Windows' open animation.
                focus: early,
                show: true,
                is_resizable: resizable,
                // Home's size; Settings' navigation and a page beside it fit in it too.
                window_min_size: resizable.then(main_window::min_size),
                // Mica behind every window in standard modes; opaque system window in High Contrast.
                window_background: backdrop,
                // An unfocused window's fades and smooth scrolling run at the screen's rate,
                // not GPUI's 30 fps default (frames still come only when something changed).
                // Energy saver and thermal pressure keep their default limits.
                inactive_frame_interval: None,
                ..Default::default()
            },
            |window, cx| {
                measure::stamp("window_made");
                // Cloaked first thing, before anything is laid out; on GPUI's test platform
                // (no window handle) and if DWM refuses, the window shows as it is made.
                if !early && hwnd(window).is_some_and(snip_win::cloak_window) {
                    shown.set(false);
                    let settle: Option<Box<dyn FnOnce() + Send>> = reveal_waits().then(|| {
                        Box::new(|| {
                            snip_win::wait_for_composition();
                        }) as Box<dyn FnOnce() + Send>
                    });
                    let reveal = Reveal {
                        uncover: Box::new(|hwnd| {
                            if let Some(hwnd) = hwnd {
                                snip_win::uncover_window(hwnd);
                            }
                            if measure::close_after().is_some() {
                                out(&format!("uncovered_unix_us={}", measure::unix_us()));
                            }
                        }),
                        settle,
                        show: Box::new(|hwnd| {
                            if let Some(hwnd) = hwnd {
                                snip_win::show_uncovered(hwnd);
                                snip_win::bring_to_front(hwnd);
                            }
                            if measure::close_after().is_some() {
                                out(&format!("revealed_unix_us={}", measure::unix_us()));
                            }
                        }),
                    };
                    reveal_after_first_frame(window, cx, Rc::clone(&shown), reveal);
                }
                // Dark and light mode through GPUI too, for when the colour watch is missing.
                window
                    .observe_window_appearance(|_, cx| follow_theme(cx))
                    .detach();
                if let Some(after) = measure {
                    report_first_frames(window, after);
                }
                let store = store
                    .take()
                    .unwrap_or_else(|| SettingsStore::load_with(Box::new((*core).clone())));
                let content: AnyView = match open {
                    Open::Home | Open::Settings(_) => {
                        let link = Arc::clone(&core) as Arc<dyn crate::client::CoreLink>;
                        let reload_core = Arc::clone(&core);
                        let view = cx.new(|cx| {
                            MainWindow::new(
                                link,
                                store,
                                move || SettingsStore::load_with(Box::new((*reload_core).clone())),
                                open,
                                window,
                                cx,
                            )
                        });
                        main = Some(view.downgrade());
                        view.into()
                    }
                    Open::FirstRun => cx.new(|cx| FirstRunPage::new(store, window, cx)).into(),
                };
                let root = cx.new(|_| WindowShell(content));
                // Windows' "Animation effects" and High Contrast state read again each time a
                // window comes forward (Windows sends GPUI no change for reduce-motion or
                // High Contrast): a switch turned in Settings counts from the next look at snip.
                root.update(cx, |_, cx| {
                    cx.observe_window_activation(window, |_, window, cx| {
                        if window.is_window_active() {
                            follow_theme_on_activate(cx);
                            crate::widgets::motion::apply_system_reduce_motion(cx);
                            crate::widgets::tooltip::refresh_tip_delay();
                        }
                    })
                    .detach();
                });
                root
            },
        )
        .map_err(|e| format!("{e:#}"))?;
    Ok(Opened {
        handle,
        main,
        shown,
    })
}

/// How a window held back for its first frame comes on the screen, in three steps, each
/// given the window's handle (none on GPUI's test platform).
struct Reveal {
    /// On the UI thread: hides the window and lifts its cloak (it stays off the screen).
    uncover: Step,
    /// Off the UI thread, between the two: waits until DWM has taken the uncover in (one
    /// compositor pass). None: no wait.
    settle: Option<Box<dyn FnOnce() + Send>>,
    /// On the UI thread, last: shows and activates the window, unless it closed meanwhile.
    show: Step,
}

/// A step of a [`Reveal`] on the UI thread, given the window's handle.
type Step = Box<dyn FnOnce(Option<isize>)>;

/// Runs `reveal` (outside any update of the program, since showing and activating a window
/// sends it messages at once) right after the window's first frame has been presented, or
/// [`FIRST_FRAME_WAIT`] after now if no frame comes; once, and sets `shown` as it shows.
fn reveal_after_first_frame(
    window: &mut Window,
    cx: &mut App,
    shown: Rc<Cell<bool>>,
    reveal: Reveal,
) {
    let pending = Rc::new(Cell::new(Some(reveal)));
    let (on_frame, on_frame_shown) = (Rc::clone(&pending), Rc::clone(&shown));
    // Next-frame callbacks run as the frame starts; the frame is drawn and presented in the
    // same turn right after, so the task spawned here runs once it is presented.
    window.on_next_frame(move |window, cx| {
        window
            .spawn(cx, async move |cx| {
                run_reveal(&on_frame, on_frame_shown, cx).await;
            })
            .detach();
    });
    window
        .spawn(cx, async move |cx| {
            cx.background_executor().timer(FIRST_FRAME_WAIT).await;
            run_reveal(&pending, shown, cx).await;
        })
        .detach();
}

/// The steps of the [`Reveal`] in `pending`, if it has not run yet.
async fn run_reveal(
    pending: &Cell<Option<Reveal>>,
    shown: Rc<Cell<bool>>,
    cx: &mut AsyncWindowContext,
) {
    let Some(reveal) = pending.take() else {
        return;
    };
    let handle = cx.update(|window, _| hwnd(window)).ok().flatten();
    (reveal.uncover)(handle);
    let show = Rc::new(Cell::new(Some(reveal.show)));
    if let Some(settle) = reveal.settle {
        // Shown anyway once the cap runs out; whichever comes first shows it.
        let (capped, capped_shown) = (Rc::clone(&show), Rc::clone(&shown));
        cx.spawn(async move |cx| {
            cx.background_executor().timer(SETTLE_CAP).await;
            show_revealed(&capped, &capped_shown, handle, cx);
        })
        .detach();
        cx.background_executor()
            .spawn(async move { settle() })
            .await;
    }
    show_revealed(&show, &shown, handle, cx);
}

/// The [`Reveal`]'s last step, once, unless the window closed meanwhile.
fn show_revealed(
    show: &Cell<Option<Step>>,
    shown: &Cell<bool>,
    handle: Option<isize>,
    cx: &mut AsyncWindowContext,
) {
    if cx.update(|_, _| ()).is_err() {
        return;
    }
    if let Some(show) = show.take() {
        shown.set(true);
        show(handle);
    }
}

/// The `HWND` of a GPUI window (none on GPUI's test platform).
pub(crate) fn hwnd(window: &Window) -> Option<isize> {
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
        _ => None,
    }
}

/// Prints one line to standard output; a missing or closed output is ignored.
fn out(line: &str) {
    let mut stdout = std::io::stdout().lock();
    let _ = writeln!(stdout, "{line}");
    let _ = stdout.flush();
}

/// Prints the open's phases and the time of the window's first frame, then of the next one
/// (the first frame has been presented by then), and closes the window `after` the first.
fn report_first_frames(window: &mut Window, after: Duration) {
    window.on_next_frame(move |window, cx| {
        let first = measure::unix_us();
        for line in measure::take_lines() {
            out(&line);
        }
        out(&format!("first_frame_unix_us={first}"));
        window.on_next_frame(|_, _| out(&format!("presented_unix_us={}", measure::unix_us())));
        window
            .spawn(cx, async move |cx| {
                cx.background_executor().timer(after).await;
                let _ = cx.update(|window, _| window.remove_window());
            })
            .detach();
    });
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use gpui::{Context, IntoElement, Render, TestAppContext, div};

    use super::*;

    /// A window with nothing in it.
    struct Blank;

    impl Render for Blank {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    const STAY: Duration = Duration::from_secs(60);

    fn test_core() -> Arc<CoreClient> {
        Arc::new(CoreClient::on_pipe(String::new()))
    }

    /// The program's state on GPUI's test platform (no window on the screen), started with
    /// the GPU, staying [`STAY`] after its last window.
    fn start(cx: &mut TestAppContext) {
        cx.update(|cx| {
            install(theme_from_system(), test_core(), STAY, true, true, cx);
        });
    }

    /// Whether the program holds the GPU, counts down idle, and is ending.
    fn state(cx: &mut TestAppContext) -> (bool, bool, bool) {
        cx.read(|cx| {
            let s = cx.global::<State>();
            (s.windowed, s.idle.is_some(), s.ending)
        })
    }

    fn close(cx: &mut TestAppContext, window: gpui::WindowHandle<Blank>) {
        window
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
    }

    #[gpui::test]
    fn the_last_window_closing_leaves_the_program_idle_then_a_window_wakes_it(
        cx: &mut TestAppContext,
    ) {
        start(cx);
        let first = cx.add_window(|_, _| Blank);
        let second = cx.add_window(|_, _| Blank);
        close(cx, first);
        assert_eq!(state(cx), (true, false, false), "a window is still open");

        close(cx, second);
        assert_eq!(
            state(cx),
            (false, true, false),
            "the GPU let go, counting down"
        );
        cx.executor().advance_clock(STAY - Duration::from_millis(1));
        cx.run_until_parked();
        assert_eq!(state(cx), (false, true, false), "still there");

        let woken = cx.update(|cx| take_ask(Ask::Open(Open::Settings(None)), cx));
        let (open, attach) = woken.unwrap();
        assert_eq!(open, Open::Settings(None));
        assert!(
            attach.is_some(),
            "the GPU is asked back before the window opens"
        );
        assert_eq!(state(cx), (true, false, false));
        cx.executor().advance_clock(STAY);
        cx.run_until_parked();
        assert_eq!(state(cx), (true, false, false), "the count stopped");

        // Open already: nothing to take back.
        let again = cx.update(|cx| take_ask(Ask::Open(Open::Home), cx)).unwrap();
        assert!(again.1.is_none());
    }

    #[gpui::test]
    fn an_idle_program_ends_when_its_count_runs_out(cx: &mut TestAppContext) {
        start(cx);
        let only = cx.add_window(|_, _| Blank);
        close(cx, only);
        cx.executor().advance_clock(STAY);
        cx.run_until_parked();
        assert_eq!(state(cx), (false, true, true));
    }

    #[gpui::test]
    fn warm_takes_the_gpu_ahead_until_cool_and_the_idle_count_goes_on(cx: &mut TestAppContext) {
        start(cx);
        let window = cx.add_window(|_, _| Blank);
        assert!(cx.update(|cx| take_ask(Ask::Warm, cx)).is_none());
        assert!(cx.update(|cx| take_ask(Ask::Cool, cx)).is_none());
        assert_eq!(
            state(cx),
            (true, false, false),
            "open: still open, with the GPU"
        );

        close(cx, window);
        assert_eq!(state(cx), (false, true, false), "idle, headless");
        assert!(cx.update(|cx| take_ask(Ask::Warm, cx)).is_none());
        assert_eq!(
            state(cx),
            (true, true, false),
            "the GPU ahead, still counting"
        );
        assert!(cx.update(|cx| take_ask(Ask::Cool, cx)).is_none());
        assert_eq!(
            state(cx),
            (false, true, false),
            "the menu closed: the GPU goes"
        );

        // No `cool`: the GPU goes after WARM_LINGER; the program stays its whole count.
        cx.update(|cx| take_ask(Ask::Warm, cx));
        cx.executor().advance_clock(WARM_LINGER);
        cx.run_until_parked();
        assert_eq!(state(cx), (false, true, false));
        cx.executor().advance_clock(STAY - WARM_LINGER);
        cx.run_until_parked();
        assert_eq!(state(cx), (false, true, true), "and ends as before");
    }

    #[gpui::test]
    fn a_window_after_warm_finds_the_gpu_and_keeps_it(cx: &mut TestAppContext) {
        start(cx);
        let first = cx.add_window(|_, _| Blank);
        close(cx, first);
        cx.update(|cx| take_ask(Ask::Warm, cx));
        let (_, attach) = cx.update(|cx| take_ask(Ask::Open(Open::Home), cx)).unwrap();
        assert!(attach.is_none(), "nothing to make after the click");
        let _window = cx.add_window(|_, _| Blank);
        cx.executor().advance_clock(WARM_LINGER);
        cx.run_until_parked();
        assert_eq!(state(cx), (true, false, false), "kept for the window");
    }

    /// Holds `window` back as a new window is ([`reveal_after_first_frame`]), logging its
    /// reveal's steps (one compositor pass waited when `wait`); the window's `shown` flag
    /// beside.
    fn hold(
        cx: &mut TestAppContext,
        window: gpui::WindowHandle<Blank>,
        wait: bool,
    ) -> (Arc<std::sync::Mutex<Vec<&'static str>>>, Rc<Cell<bool>>) {
        let steps = Arc::new(std::sync::Mutex::new(Vec::new()));
        let shown = Rc::new(Cell::new(false));
        let log = |step: &'static str| {
            let steps = Arc::clone(&steps);
            move || steps.lock().unwrap().push(step)
        };
        let (uncover, settle, show) = (log("uncover"), log("settle"), log("show"));
        let flag = Rc::clone(&shown);
        let reveal = Reveal {
            uncover: Box::new(move |_| uncover()),
            settle: wait.then(|| Box::new(settle) as Box<dyn FnOnce() + Send>),
            show: Box::new(move |_| show()),
        };
        window
            .update(cx, |_, window, cx| {
                reveal_after_first_frame(window, cx, flag, reveal);
            })
            .unwrap();
        (steps, shown)
    }

    fn steps_of(steps: &std::sync::Mutex<Vec<&'static str>>) -> Vec<&'static str> {
        steps.lock().unwrap().clone()
    }

    #[gpui::test]
    fn a_new_window_shows_only_after_its_first_frame(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, _| Blank);
        let (steps, shown) = hold(cx, window, false);
        cx.run_until_parked();
        assert!(steps_of(&steps).is_empty(), "no frame yet: still held back");
        assert!(!shown.get());

        window
            .update(cx, |_, window, cx| window.simulate_next_frame(cx))
            .unwrap();
        cx.run_until_parked();
        assert_eq!(
            steps_of(&steps),
            ["uncover", "show"],
            "shown once its first frame is out"
        );
        assert!(shown.get());

        cx.executor().advance_clock(FIRST_FRAME_WAIT);
        window
            .update(cx, |_, window, cx| window.simulate_next_frame(cx))
            .unwrap();
        cx.run_until_parked();
        assert_eq!(steps_of(&steps), ["uncover", "show"], "and only once");
    }

    /// Windows' open animation plays only for a show DWM sees after the uncloak: the show
    /// waits for the compositor pass.
    #[gpui::test]
    fn a_held_back_window_is_shown_only_after_dwm_took_the_uncloak_in(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, _| Blank);
        let (steps, shown) = hold(cx, window, true);
        window
            .update(cx, |_, window, cx| window.simulate_next_frame(cx))
            .unwrap();
        cx.run_until_parked();
        assert_eq!(steps_of(&steps), ["uncover", "settle", "show"]);
        assert!(shown.get());
        cx.executor().advance_clock(SETTLE_CAP);
        cx.run_until_parked();
        assert_eq!(
            steps_of(&steps),
            ["uncover", "settle", "show"],
            "the cap shows nothing again"
        );
    }

    #[gpui::test]
    fn a_window_whose_first_frame_never_comes_shows_anyway(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, _| Blank);
        let (steps, shown) = hold(cx, window, false);
        cx.executor()
            .advance_clock(FIRST_FRAME_WAIT - Duration::from_millis(1));
        cx.run_until_parked();
        assert!(steps_of(&steps).is_empty());
        cx.executor().advance_clock(Duration::from_millis(1));
        cx.run_until_parked();
        assert_eq!(
            steps_of(&steps),
            ["uncover", "show"],
            "the wait ran out: it shows"
        );
        assert!(shown.get());
    }

    #[test]
    fn window_backdrop_uses_mica_alt_and_opaque_in_high_contrast() {
        assert_eq!(
            window_backdrop(Theme::standard(true, [0x00, 0x78, 0xd4])),
            WindowBackgroundAppearance::MicaAltBackdrop
        );
        assert_eq!(
            window_backdrop(Theme::standard(false, [0x00, 0x5f, 0xb8])),
            WindowBackgroundAppearance::MicaAltBackdrop
        );
        let hc = Theme {
            high_contrast: Some(snip_win::HighContrastColors {
                window: [0, 0, 0],
                window_text: [255, 255, 255],
                highlight: [26, 235, 255],
                highlight_text: [0, 0, 0],
                gray_text: [63, 242, 63],
                hotlight: [255, 255, 0],
                btn_face: [0, 0, 0],
                btn_text: [255, 255, 255],
                face_3d: [0, 0, 0],
            }),
            ..Theme::standard(true, [0x00, 0x78, 0xd4])
        };
        assert_eq!(window_backdrop(hc), WindowBackgroundAppearance::Opaque);
    }

    #[gpui::test]
    fn a_warm_start_keeps_the_gpu_for_its_count(cx: &mut TestAppContext) {
        cx.update(|cx| {
            install(theme_from_system(), test_core(), STAY, true, true, cx);
            count_down(WARM_LINGER, cx);
        });
        assert_eq!(
            state(cx),
            (true, true, false),
            "the device is kept, waiting"
        );
        // A window asked for now finds the GPU there: nothing to wait for.
        assert!(cx.update(wake).is_none());
        assert_eq!(state(cx), (true, false, false));
        cx.update(|cx| count_down(WARM_LINGER, cx));
        cx.executor().advance_clock(WARM_LINGER);
        cx.run_until_parked();
        assert_eq!(state(cx), (true, true, true), "no window came: it leaves");
    }

    #[gpui::test]
    fn a_warm_start_waits_headless_for_its_first_window(cx: &mut TestAppContext) {
        cx.update(|cx| {
            install(theme_from_system(), test_core(), STAY, false, true, cx);
            go_idle(WARM_LINGER, cx);
        });
        assert_eq!(state(cx), (false, true, false));
        cx.executor().advance_clock(WARM_LINGER);
        cx.run_until_parked();
        assert_eq!(state(cx), (false, true, true), "no window came: it leaves");
    }

    #[gpui::test]
    fn activate_skips_uisettings_when_colour_watch_is_alive(cx: &mut TestAppContext) {
        let sentinel = Theme::standard(true, [0x12, 0x34, 0x56]);
        cx.update(|cx| {
            install(sentinel, test_core(), STAY, true, true, cx);
            cx.global_mut::<State>().colour_watch_alive = true;
            follow_theme_on_activate(cx);
        });
        cx.read(|cx| {
            let current = cx.global::<State>().theme;
            assert_eq!(current.dark, sentinel.dark);
            assert_eq!(current.accent, sentinel.accent);
            assert_eq!(current.high_contrast, snip_win::high_contrast_colors());
        });
    }
}
