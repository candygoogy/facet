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
//! A new window is made hidden and shown for the first time once it is made: GPUI presents
//! its first frame as Windows tells it the window is about to show (`WM_SHOWWINDOW`), so no
//! empty Mica window is ever seen, and DWM plays Windows' open animation over that frame
//! (it plays it only for a window's first show, never for an uncloak or a show after a
//! hide).

use std::cell::Cell;
use std::collections::HashMap;
use std::io::Write as _;
use std::rc::Rc;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use async_channel::{Receiver, Sender, unbounded};
use gpui::{
    AnyView, App, AppContext as _, Bounds, Context, Global, GraphicalEnvironment, IntoElement,
    ParentElement as _, QuitMode, Render, Styled as _, Task, TitlebarOptions, WeakEntity, Window,
    WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowOptions, WindowingRequest, div,
    px, size,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use snip_win::{ColourWatch, GraphicsAhead, InstanceGuard};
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
/// The variable that replaces [`LINGER`], in milliseconds; read only with the `test-hooks`
/// feature.
#[cfg(feature = "test-hooks")]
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
    /// The idle count ran out or cleanup asked the program to end.
    ending: bool,
    /// Settings and Welcome write off the UI thread. A queued batch starts
    /// before the previous batch reports completion here.
    writes: usize,
    /// An explicit quit or cleanup request. A failed write allows a retry.
    quit_after_writes: bool,
    /// An idle deadline can expire while cleanup waits for a write. Only
    /// opening a window cancels it, even if the write failed.
    idle_expired: bool,
    /// Waiting for a newly opened main window's initial `core.status()` reply to decide
    /// whether to show Welcome (avoids issuing a duplicate `Request::Status` pipe call).
    check_welcome_on_status: bool,
    /// Kept alive here once [`watch_colours`] finishes initializing off-thread.
    colour_watch: Option<ColourWatch>,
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
    /// The window is on the screen: false until its first show ([`show_once_made`]), which
    /// brings it forward itself.
    shown: Rc<Cell<bool>>,
    /// Dropped with the very window that asked to install, even if the helper stays warm.
    install_window: Option<std::os::windows::io::OwnedHandle>,
}

pub(crate) fn remember_install_window(version: &str, cx: &mut App) {
    if cx.has_global::<State>()
        && let Some(main) = cx.global_mut::<State>().windows.get_mut(&Kind::Main)
    {
        main.install_window = snip_update::install_window(version);
    }
}

/// What [`read_ahead`] reads.
struct Reads {
    theme: Theme,
    core: Arc<CoreClient>,
    settings: Option<SettingsRead>,
}

/// Windows' look and the settings file, read on a thread of their own while GPUI starts, and
/// the graphics cards, listed on another when GPUI will take the GPU as it starts.
pub struct ReadAhead(Option<JoinHandle<Reads>>, Option<GraphicsAhead>);

/// Starts reading Windows' look (its first WinRT call takes a few milliseconds) and, when
/// `ask` opens a window, the settings file, off the UI thread, so the reads overlap GPUI's
/// own start. Call once this copy holds the single instance, before [`run`].
pub fn read_ahead(ask: Ask) -> ReadAhead {
    let settings = matches!(ask, Ask::Open(_) | Ask::Updated);
    let graphics = (!starts_headless(ask)).then(snip_win::list_graphics_ahead);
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
    ReadAhead(thread.ok(), graphics)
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
pub fn run(ask: Ask, mut ahead: ReadAhead, guard: &InstanceGuard) {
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
    #[cfg(feature = "test-hooks")]
    measure::stamp("platform_ready");
    // A warm start (the tray menu opened) makes the GPU's device now, so the click that
    // follows within WARM_LINGER opens its window without making one; it is let go once a
    // window has opened and closed, at `cool`, or the program ends with the count.
    // `SNIP_UI_WARM_HEADLESS=1` starts headless as before, for an A/B of the open.
    let warm_ahead = !warm_starts_headless();
    let headless = starts_headless(ask);
    let app = if headless {
        app.with_windowing(WindowingRequest::Headless)
    } else {
        app
    };
    app.run(move |cx: &mut App| {
        measure::stamp("app_ready");
        // GPUI has its device by now.
        drop(ahead.1.take());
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
            Ask::Open(open) => show(
                open,
                measure,
                reads.settings.map(WindowRead::Ready),
                false,
                cx,
            ),
            Ask::Updated => show(
                Open::Home,
                measure,
                reads.settings.map(WindowRead::Ready),
                true,
                cx,
            ),
            // The GPU stays for the count: the window it is warm for may come any moment.
            Ask::Warm | Ask::Cool => count_down(WARM_LINGER, cx),
            Ask::Uninstall => quit(cx),
        }
        spawn_event_loop(watch, rx, measure, cx);
    });
}

/// Keeps the background [`ColourWatch`] task alive without blocking the `rx` event loop: an
/// immediate `Event::Ask` after a warm start is serviced right away instead of waiting behind
/// cold WinRT `UISettings` initialization.
fn spawn_event_loop(
    watch: Task<Option<ColourWatch>>,
    rx: Receiver<Event>,
    measure: Option<Duration>,
    cx: &mut App,
) {
    cx.spawn(async move |cx| {
        if let Some(watch) = watch.await {
            cx.update(|cx| {
                let state = cx.global_mut::<State>();
                // Started as the program ends: gone at once, as [`quit`] does.
                if state.ending {
                    drop(watch);
                    return;
                }
                state.colour_watch = Some(watch);
                state.colour_watch_alive = true;
            });
        }
    })
    .detach();
    cx.spawn(async move |cx| {
        while let Ok(event) = rx.recv().await {
            match event {
                Event::Ask(ask) => {
                    let (launch, settings) = cx.update(|cx| {
                        // On Windows wake can attach the device inside
                        // request_windowing, before it returns the task.
                        let settings = read_when_opening(ask, cx).then(|| {
                            WindowRead::Reading(cx.background_spawn(async {
                                let read = SettingsStore::read_ahead();
                                measure::stamp("settings_read");
                                read
                            }))
                        });
                        (take_ask(ask, cx), settings)
                    });
                    let (open, attach) = match launch {
                        Some(Launch::Show(open, attach)) => (open, attach),
                        Some(Launch::Warm(attach)) => {
                            // A click can already be in the queue. Finish the warm-up
                            // before deciding that click needs no device.
                            if let Err(e) = attach.await {
                                warn!("warm: cannot take the GPU: {e:#}");
                                cx.update(|cx| {
                                    if cx.graphical_environment().is_none() {
                                        let state = cx.global_mut::<State>();
                                        state.windowed = false;
                                        state.cooling = None;
                                    }
                                });
                            }
                            continue;
                        }
                        None => continue,
                    };
                    if let Some(attach) = attach {
                        if let Err(e) = attach.await {
                            warn!("window: cannot take the GPU back: {e:#}");
                        }
                        measure::stamp("gpu_attached");
                    }
                    cx.update(|cx| show(open, measure, settings, ask == Ask::Updated, cx));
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
}

/// Whether GPUI starts without the GPU for `ask`.
fn starts_headless(ask: Ask) -> bool {
    match ask {
        Ask::Open(_) | Ask::Updated => false,
        Ask::Warm => warm_starts_headless(),
        // Not started for (`main` ends first); nothing to hold the GPU for.
        Ask::Cool | Ask::Uninstall => true,
    }
}

/// `SNIP_UI_WARM_HEADLESS=1`: a warm start waits headless for its first window, which then
/// makes the GPU's device after the click (the behaviour before 2026-12-10). Only with the
/// `test-hooks` feature.
fn warm_starts_headless() -> bool {
    snip_win::test_var_os!("SNIP_UI_WARM_HEADLESS")
        .is_some_and(|v| v.to_str().map(str::trim) == Some("1"))
}

/// `SNIP_UI_LINGER_MS` (only with the `test-hooks` feature), else [`LINGER`].
fn linger_from_env() -> Duration {
    snip_win::test_var_os!(LINGER_VAR)
        .and_then(|v| v.into_string().ok())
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
        writes: 0,
        quit_after_writes: false,
        idle_expired: false,
        check_welcome_on_status: false,
        colour_watch: None,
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
fn warm(cx: &mut App) -> Option<Task<gpui::Result<()>>> {
    let state = cx.global::<State>();
    if !state.warm_ahead || state.ending || !cx.windows().is_empty() {
        return None;
    }
    let attach = if state.windowed {
        None
    } else {
        cx.global_mut::<State>().windowed = true;
        // As [`wake`] would, which finds the GPU held then and reads nothing.
        read_look_again(cx);
        Some(cx.request_windowing(WindowingRequest::Windowed(GraphicalEnvironment::detect())))
    };
    let cooling = cx.spawn(async move |cx| {
        cx.background_executor().timer(WARM_LINGER).await;
        cx.update(let_gpu_go);
    });
    cx.global_mut::<State>().cooling = Some(cooling);
    attach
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
        let state = cx.global_mut::<State>();
        if state.writes != 0 {
            state.idle_expired = true;
        } else {
            quit(cx);
        }
    }
}

/// Views in isolation (tests) have no application state.
pub(crate) fn write_started(cx: &mut App) {
    if cx.has_global::<State>() {
        cx.global_mut::<State>().writes += 1;
    }
}

pub(crate) fn write_finished(saved: bool, cx: &mut App) {
    if !cx.has_global::<State>() {
        return;
    }
    let state = cx.global_mut::<State>();
    state.writes -= 1;
    // Keep the error and the option to try again in the open window.
    if !saved {
        state.quit_after_writes = false;
    }
    if state.writes == 0 && (state.quit_after_writes || state.idle_expired) {
        quit(cx);
    }
}

/// Ends the program. The colour watch goes first, here on the UI thread while COM still
/// runs: left to GPUI's teardown, its unsubscribe ran after COM had shut down on this
/// thread, into a `UISettings` whose code Windows may have unloaded by then (an access
/// violation in `ColourWatch`'s drop, facet-ui 0.4.0, 2026-12-15).
pub(crate) fn quit(cx: &mut App) {
    let state = cx.global_mut::<State>();
    if state.writes != 0 {
        state.quit_after_writes = true;
        return;
    }
    // As when the write fails after the request: the window stays with its Try again, and
    // the next request finds it saved or closed. With no window left nothing holds this up.
    if !cx.windows().is_empty() && crate::settings::save_waits(cx) {
        tracing::info!("staying open: a setting could not be saved yet");
        cx.global_mut::<State>().quit_after_writes = false;
        return;
    }
    let state = cx.global_mut::<State>();
    state.ending = true;
    state.colour_watch_alive = false;
    drop(state.colour_watch.take());
    cx.quit();
}

/// A launch that needs the GPU or a window. The event loop finishes
/// one before handling the next launch.
enum Launch {
    Warm(Task<gpui::Result<()>>),
    Show(Open, Option<Task<gpui::Result<()>>>),
}

/// A launch can be in the queue when cleanup arrives or already
/// waiting for the GPU. Neither should reopen the helper during exit.
fn can_launch(cx: &App) -> bool {
    let state = cx.global::<State>();
    !state.ending && !state.quit_after_writes
}

/// A cold start already has the file. On a later launch it can be read
/// while the GPU or a new main window is being made.
enum WindowRead {
    Ready(SettingsRead),
    Reading(Task<SettingsRead>),
}

/// Never read ahead of a pending save or for an existing window.
/// Welcome needs the file before sizing, so only a GPU wake can overlap it.
fn read_when_opening(ask: Ask, cx: &App) -> bool {
    let kind = match ask {
        Ask::Open(open) => open.kind(),
        Ask::Updated => Kind::Main,
        _ => return false,
    };
    let state = cx.global::<State>();
    can_launch(cx)
        && state.writes == 0
        && !state.windows.contains_key(&kind)
        && (!state.windowed || kind == Kind::Main)
}

fn take_ask(ask: Ask, cx: &mut App) -> Option<Launch> {
    if matches!(ask, Ask::Open(_) | Ask::Updated | Ask::Warm) && !can_launch(cx) {
        return None;
    }
    match ask {
        Ask::Warm => warm(cx).map(Launch::Warm),
        Ask::Cool => {
            cx.global_mut::<State>().cooling = None;
            let_gpu_go(cx);
            None
        }
        Ask::Uninstall => {
            quit(cx);
            None
        }
        Ask::Open(open) => Some(Launch::Show(open, wake(cx))),
        Ask::Updated => Some(Launch::Show(Open::Home, wake(cx))),
    }
}

/// A window was asked for: the idle count stops, and an idle program reads Windows' look
/// again and asks for the GPU back (the task to wait for before the window opens).
fn wake(cx: &mut App) -> Option<Task<gpui::Result<()>>> {
    let state = cx.global_mut::<State>();
    state.idle = None;
    state.idle_expired = false;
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
fn show(
    open: Open,
    measure: Option<Duration>,
    settings: Option<WindowRead>,
    after_update: bool,
    cx: &mut App,
) {
    if !can_launch(cx) {
        return;
    }
    let kind = open.kind();
    let wants_welcome_check = matches!(open, Open::Home | Open::Settings(_));
    // A user launch that raced the restart already chose its window and focus.
    if after_update {
        if cx.global::<State>().windows.contains_key(&kind) {
            return;
        }
    } else if bring_forward(open, cx) {
        if wants_welcome_check {
            welcome_if_setup_due(cx);
        }
        return;
    }
    match open_window(open, measure, settings, after_update, cx) {
        Ok(opened) => {
            // A cold start's window comes forward by itself; a running program's needs the
            // right its asker handed over (`AllowSetForegroundWindow`), used here. Nothing
            // happens to a window that is in front already. A window made hidden does this
            // as it first shows.
            if !after_update && opened.shown.get() {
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
                    show(Open::FirstRun, None, None, false, cx);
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
        cx.defer(|cx| show(Open::FirstRun, None, None, false, cx));
    }
}

/// Opens the Welcome page, or brings it forward: Home's and Settings' "Finish setup". Views
/// made without the program around them (tests) open nothing.
pub(crate) fn open_welcome(cx: &mut App) {
    if cx.has_global::<State>() {
        cx.defer(|cx| show(Open::FirstRun, None, None, false, cx));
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
            // A window not shown yet comes forward as it first shows.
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
    settings: Option<WindowRead>,
    after_update: bool,
    cx: &mut App,
) -> Result<Opened, String> {
    // Each window reads the settings file as it opens (Core may have changed it while the
    // program was idle), reusing a read started ahead when given.
    let core = Arc::clone(&cx.global::<State>().core);
    let mut settings = settings;
    let mut load = |cx: &App| {
        let tell = Box::new((*core).clone());
        let ahead = match settings.take() {
            Some(WindowRead::Ready(read)) => read,
            // The background task only reads the file. It never needs
            // this thread, even if the file is still being parsed.
            Some(WindowRead::Reading(read)) => {
                #[cfg(feature = "test-hooks")]
                measure::stamp("settings_needed");
                let settings = cx.foreground_executor().block_on(read);
                #[cfg(feature = "test-hooks")]
                measure::stamp("settings_joined");
                settings
            }
            None => return SettingsStore::load_with(tell),
        };
        SettingsStore::from_read_with(ahead, tell)
    };
    // Only Welcome needs the file to size the window. Home and Settings
    // can finish making the window before waiting for the background read.
    let store = matches!(open, Open::FirstRun).then(|| load(cx));
    let (width, height, resizable) = layout(open, store.as_ref());
    let bounds = Bounds::centered(None, size(px(width), px(height)), cx);
    let mut main = None;
    let backdrop = window_backdrop(cx.global::<State>().theme);
    // Made hidden, the window is shown once it is made ([`show_once_made`]).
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
                focus: false,
                show: false,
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
                // On GPUI's test platform (no window handle) nothing shows it.
                if let Some(hwnd) = hwnd(window) {
                    shown.set(false);
                    if let Err(e) = snip_win::taskbar::identify(hwnd) {
                        warn!("window: cannot group taskbar button: {e}");
                    }
                    let rect = client_rect_of(bounds, snip_win::primary_scale());
                    let show = Box::new(move || {
                        if after_update {
                            if !snip_win::show_without_activation(hwnd, rect) {
                                warn!("window: cannot show Home after the update");
                            }
                        } else {
                            snip_win::show_first_time(hwnd, rect);
                            snip_win::bring_to_front(hwnd);
                        }
                        if measure::close_after().is_some() {
                            out(&format!("shown_unix_us={}", measure::unix_us()));
                        }
                    });
                    show_once_made(window, cx, Rc::clone(&shown), show);
                }
                // Dark and light mode through GPUI too, for when the colour watch is missing.
                window
                    .observe_window_appearance(|_, cx| follow_theme(cx))
                    .detach();
                if let Some(after) = measure {
                    report_first_frames(window, after);
                }
                let store = store.unwrap_or_else(|| load(cx));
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
                        if after_update && let Some(home) = view.read(cx).home_view() {
                            home.update(cx, |home, cx| home.announce_update(cx));
                        }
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
        install_window: None,
    })
}

/// Runs `show`, the first show of a window made hidden, once the update that made it is
/// over (showing a window sends it messages at once, and GPUI presents its first frame in
/// one of them), unless the window closed meanwhile; sets `shown` as it runs.
fn show_once_made(
    window: &mut Window,
    cx: &mut App,
    shown: Rc<Cell<bool>>,
    show: Box<dyn FnOnce()>,
) {
    window
        .spawn(cx, async move |cx| {
            if cx.update(|_, _| ()).is_ok() {
                shown.set(true);
                show();
            }
        })
        .detach();
}

/// `bounds` (a client area in GPUI's logical pixels) in physical pixels at `scale`, rounded
/// as GPUI rounds them.
fn client_rect_of(bounds: Bounds<gpui::Pixels>, scale: f32) -> snip_win::ClientRect {
    let device = bounds.to_device_pixels(scale);
    snip_win::ClientRect {
        left: device.origin.x.0,
        top: device.origin.y.0,
        width: device.size.width.0,
        height: device.size.height.0,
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

    #[test]
    fn only_a_start_that_takes_the_gpu_lists_the_graphics_cards_ahead() {
        for ask in [
            Ask::Open(Open::Home),
            Ask::Open(Open::Settings(None)),
            Ask::Open(Open::FirstRun),
            Ask::Updated,
            Ask::Warm,
        ] {
            assert!(!starts_headless(ask), "{ask:?}");
        }
        for ask in [Ask::Cool, Ask::Uninstall] {
            assert!(starts_headless(ask), "{ask:?}");
        }
    }

    #[gpui::test]
    fn read_ahead_only_for_a_new_window_and_after_the_last_write(cx: &mut TestAppContext) {
        let home = Ask::Open(Open::Home);
        let settings = Ask::Open(Open::Settings(None));
        let welcome = Ask::Open(Open::FirstRun);
        cx.update(|cx| {
            install(
                Theme::standard(false, [0; 3]),
                test_core(),
                STAY,
                false,
                true,
                cx,
            );
            for ask in [home, settings, welcome, Ask::Updated] {
                assert!(read_when_opening(ask, cx));
            }
            for ask in [Ask::Warm, Ask::Cool, Ask::Uninstall] {
                assert!(!read_when_opening(ask, cx));
            }
            cx.global_mut::<State>().windowed = true;
            assert!(!read_when_opening(welcome, cx));
            write_started(cx);
            write_started(cx);
            write_finished(true, cx);
            assert!(!read_when_opening(home, cx));
            assert!(!read_when_opening(Ask::Updated, cx));
            write_finished(true, cx);
            assert!(read_when_opening(settings, cx));
        });
        let handle = cx.add_window(|_, cx| WindowShell(cx.new(|_| Blank).into()));
        cx.update(|cx| {
            cx.global_mut::<State>().windows.insert(
                Kind::Main,
                Opened {
                    handle,
                    main: None,
                    shown: Rc::new(Cell::new(true)),
                    install_window: None,
                },
            );
            for ask in [home, settings, Ask::Updated] {
                assert!(!read_when_opening(ask, cx));
            }
        });
    }

    #[gpui::test]
    fn install_window_marker_ends_with_the_requesting_window(cx: &mut TestAppContext) {
        cx.update(|cx| {
            install(
                Theme::standard(false, [0; 3]),
                test_core(),
                STAY,
                true,
                true,
                cx,
            );
            remember_install_window("99.7.1", cx);
            assert!(cx.global::<State>().windows.is_empty());
        });
        let handle = cx.add_window(|_, cx| WindowShell(cx.new(|_| Blank).into()));
        cx.update(|cx| {
            cx.global_mut::<State>().windows.insert(
                Kind::Main,
                Opened {
                    handle,
                    main: None,
                    shown: Rc::new(Cell::new(true)),
                    install_window: None,
                },
            );
            remember_install_window("99.7.1", cx);
            assert!(
                cx.global::<State>().windows[&Kind::Main]
                    .install_window
                    .is_some()
            );
            // A simultaneous user launch already opened Home. The update
            // request cannot open it again or replace that window.
            show(Open::Home, None, None, true, cx);
            assert_eq!(
                cx.global::<State>().windows[&Kind::Main].handle.window_id(),
                handle.window_id()
            );
        });
        handle
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
        assert!(cx.read(|cx| cx.global::<State>().windows.is_empty()));
        assert_eq!(state(cx), (false, true, false), "helper still alive");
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
        let Some(Launch::Show(open, attach)) = woken else {
            panic!("expected Settings to open");
        };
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
        let again = cx.update(|cx| take_ask(Ask::Open(Open::Home), cx));
        assert!(matches!(again, Some(Launch::Show(Open::Home, None))));
    }

    #[gpui::test]
    fn uninstall_ends_an_idle_helper_without_waiting_for_linger(cx: &mut TestAppContext) {
        cx.update(|cx| {
            install(
                Theme::standard(false, [0; 3]),
                test_core(),
                STAY,
                false,
                false,
                cx,
            );
            count_down(STAY, cx);
            take_ask(parse_ask(&["uninstall".to_owned()]).unwrap(), cx);
        });
        assert!(state(cx).2);
    }

    #[gpui::test]
    fn idle_expiry_waits_for_the_last_write_even_when_one_fails(cx: &mut TestAppContext) {
        cx.update(|cx| {
            install(
                Theme::standard(false, [0; 3]),
                test_core(),
                STAY,
                false,
                false,
                cx,
            );
            write_started(cx);
            count_down(STAY, cx);
        });
        cx.run_until_parked();
        cx.executor().advance_clock(STAY);
        cx.run_until_parked();
        assert!(!state(cx).2, "one write is still running");
        cx.update(|cx| {
            // Settings starts the next batch before reporting the first.
            write_started(cx);
            write_finished(false, cx);
            assert!(!cx.global::<State>().ending);
            write_finished(true, cx);
        });
        assert!(state(cx).2, "no window remains for a retry");
    }

    #[gpui::test]
    fn opening_settings_cannot_cancel_an_uninstall_waiting_for_a_write(cx: &mut TestAppContext) {
        cx.update(|cx| {
            install(
                Theme::standard(false, [0; 3]),
                test_core(),
                STAY,
                true,
                true,
                cx,
            );
            write_started(cx);
            take_ask(Ask::Uninstall, cx);
            assert!(!cx.global::<State>().ending);
            assert!(!read_when_opening(Ask::Open(Open::Settings(None)), cx));
            let late = take_ask(Ask::Open(Open::Settings(None)), cx);
            write_finished(true, cx);
            assert!(cx.global::<State>().ending, "cleanup lost its exit request");
            assert!(late.is_none());
            assert!(take_ask(Ask::Updated, cx).is_none());
        });
    }

    #[gpui::test]
    fn uninstall_keeps_the_helper_alive_on_write_failure_and_can_retry(cx: &mut TestAppContext) {
        cx.update(|cx| {
            install(
                Theme::standard(false, [0; 3]),
                test_core(),
                STAY,
                false,
                false,
                cx,
            );
            write_started(cx);
            take_ask(Ask::Uninstall, cx);
            write_finished(false, cx);
            assert!(!cx.global::<State>().ending);
            write_started(cx);
            write_finished(true, cx);
            assert!(!cx.global::<State>().ending);
            take_ask(Ask::Uninstall, cx);
        });
        assert!(state(cx).2);
    }

    /// A save that failed keeps its Try again whether the request to quit came before or
    /// after the failure. Saving it, or closing the window, lets the program end.
    #[gpui::test]
    fn quitting_keeps_a_failed_save_for_its_retry(cx: &mut TestAppContext) {
        let dir = std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .join(format!("quit-failed-save-{}", std::process::id()));
        let path = dir.join("settings.toml");
        for quit_first in [true, false] {
            // A folder by the file's name: the write fails.
            std::fs::create_dir_all(&path).unwrap();
            let store = SettingsStore::open(Some(path.clone()), Box::new((*test_core()).clone()));
            cx.update(|cx| {
                install(
                    Theme::standard(false, [0; 3]),
                    test_core(),
                    STAY,
                    false,
                    false,
                    cx,
                );
            });
            let window = cx.add_window(|_, _| Blank);
            let model = cx.update(|cx| {
                let model = cx.new(|_| crate::settings::Model::new(test_core(), store));
                model.update(cx, |m, cx| m.set(|s| s.general.tray_icon = true, cx));
                if quit_first {
                    take_ask(Ask::Uninstall, cx);
                }
                model
            });
            cx.run_until_parked();
            for _ in 0..2 {
                cx.update(|cx| {
                    assert!(crate::settings::save_waits(cx));
                    if !quit_first {
                        take_ask(Ask::Uninstall, cx);
                    }
                    assert!(!cx.global::<State>().ending, "quit first: {quit_first}");
                    assert!(can_launch(cx));
                });
            }
            if quit_first {
                std::fs::remove_dir(&path).unwrap();
                cx.update(|cx| {
                    model.update(cx, |m, cx| m.retry_write(cx));
                    take_ask(Ask::Uninstall, cx);
                });
                cx.run_until_parked();
                let saved = snip_settings::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
                assert!(saved.general.tray_icon);
                std::fs::remove_file(&path).unwrap();
                assert!(state(cx).2);
                close(cx, window);
            } else {
                close(cx, window);
                cx.update(|cx| take_ask(Ask::Uninstall, cx));
                assert!(state(cx).2);
            }
            drop(model);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn uninstall_drains_a_write_and_the_edits_queued_behind_it(cx: &mut TestAppContext) {
        let dir = std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .join(format!("uninstall-writes-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("settings.toml");
        std::fs::write(
            &path,
            "[general]\ntray_icon = false\n[recording]\nmicrophone = false\n",
        )
        .unwrap();
        let store = SettingsStore::open(Some(path.clone()), Box::new((*test_core()).clone()));
        cx.update(|cx| {
            install(
                Theme::standard(false, [0; 3]),
                test_core(),
                STAY,
                false,
                false,
                cx,
            );
            let model = cx.new(|_| crate::settings::Model::new(test_core(), store));
            model.update(cx, |m, cx| {
                m.set(|s| s.general.tray_icon = true, cx);
                m.set(|s| s.recording.microphone = true, cx);
            });
            // Both writes have been requested in one tick. Closing the window
            // drops its model before the first write can report completion.
            drop(model);
            take_ask(parse_ask(&["uninstall".to_owned()]).unwrap(), cx);
            assert!(!cx.global::<State>().ending);
        });
        cx.run_until_parked();
        let saved = snip_settings::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(saved.general.tray_icon && saved.recording.microphone);
        assert!(state(cx).2);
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
        assert!(matches!(
            cx.update(|cx| take_ask(Ask::Warm, cx)),
            Some(Launch::Warm(_))
        ));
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
    fn a_failed_warm_can_retry_when_a_window_is_requested(cx: &mut TestAppContext) {
        let (send, receive) = unbounded();
        cx.update(|cx| {
            install(
                Theme::standard(false, [0; 3]),
                test_core(),
                STAY,
                false,
                true,
                cx,
            );
            count_down(STAY, cx);
            let watch = cx.background_spawn(async { None });
            spawn_event_loop(watch, receive, None, cx);
        });
        // The test platform cannot attach a GPU. The user's next request
        // needs a fresh attempt, even before the menu has sent Cool.
        send.try_send(Event::Ask(Ask::Warm)).unwrap();
        cx.run_until_parked();
        assert!(send.is_empty());
        assert_eq!(state(cx), (false, true, false), "still idle after failure");
        cx.read(|cx| assert!(cx.global::<State>().cooling.is_none()));
        let Some(Launch::Show(Open::Home, attach)) =
            cx.update(|cx| take_ask(Ask::Open(Open::Home), cx))
        else {
            panic!("expected Home to open");
        };
        assert!(attach.is_some(), "Open skipped a needed GPU request");
        assert_eq!(state(cx), (true, false, false));
    }

    #[gpui::test]
    fn a_window_after_warm_finds_the_gpu_and_keeps_it(cx: &mut TestAppContext) {
        start(cx);
        let first = cx.add_window(|_, _| Blank);
        close(cx, first);
        cx.update(|cx| take_ask(Ask::Warm, cx));
        let Some(Launch::Show(Open::Home, attach)) =
            cx.update(|cx| take_ask(Ask::Open(Open::Home), cx))
        else {
            panic!("expected Home to open");
        };
        assert!(attach.is_none(), "nothing to make after the click");
        let _window = cx.add_window(|_, _| Blank);
        cx.executor().advance_clock(WARM_LINGER);
        cx.run_until_parked();
        assert_eq!(state(cx), (true, false, false), "kept for the window");
    }

    /// A window made hidden is shown once, after the update that made it (showing it sends
    /// it messages GPUI draws in), and not at all once it has closed.
    #[gpui::test]
    fn a_new_window_is_shown_once_after_the_update_that_made_it(cx: &mut TestAppContext) {
        let count = |shows: &Rc<Cell<u32>>| {
            let shows = Rc::clone(shows);
            Box::new(move || shows.set(shows.get() + 1)) as Box<dyn FnOnce()>
        };
        let (shows, shown) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(false)));
        let window = cx.add_window(|_, _| Blank);
        window
            .update(cx, |_, window, cx| {
                show_once_made(window, cx, Rc::clone(&shown), count(&shows));
                assert_eq!(shows.get(), 0, "not inside the update");
            })
            .unwrap();
        cx.run_until_parked();
        assert_eq!((shows.get(), shown.get()), (1, true));
        window
            .update(cx, |_, window, cx| window.simulate_next_frame(cx))
            .unwrap();
        cx.run_until_parked();
        assert_eq!(shows.get(), 1, "and only once");

        let (gone, gone_shown) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(false)));
        let closed = cx.add_window(|_, _| Blank);
        closed
            .update(cx, |_, window, cx| {
                show_once_made(window, cx, Rc::clone(&gone_shown), count(&gone));
                window.remove_window();
            })
            .unwrap();
        cx.run_until_parked();
        assert_eq!((gone.get(), gone_shown.get()), (0, false), "closed first");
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

    /// The program's end drops the colour watch itself, on the UI thread before GPUI's
    /// teardown, and a watch that starts only after that is not kept.
    #[gpui::test]
    fn the_programs_end_drops_the_colour_watch_before_teardown(cx: &mut TestAppContext) {
        cx.update(|cx| {
            install(theme_from_system(), test_core(), STAY, true, true, cx);
            let state = cx.global_mut::<State>();
            state.colour_watch = ColourWatch::start(|| {}).ok();
            state.colour_watch_alive = state.colour_watch.is_some();
            assert!(state.colour_watch_alive, "no colour watch to test with");
            end_if_idle(cx);
            let state = cx.global::<State>();
            assert!(state.ending && state.colour_watch.is_none() && !state.colour_watch_alive);
            let (_tx, rx) = unbounded();
            let late = cx.background_spawn(async { ColourWatch::start(|| {}).ok() });
            spawn_event_loop(late, rx, None, cx);
        });
        cx.run_until_parked();
        cx.read(|cx| assert!(cx.global::<State>().colour_watch.is_none()));
    }

    #[gpui::test]
    fn event_loop_processes_asks_without_waiting_for_colour_watch(cx: &mut TestAppContext) {
        let (_hold_tx, hold_rx) = async_channel::bounded::<()>(1);
        let (tx, rx) = unbounded();
        cx.update(|cx| {
            install(theme_from_system(), test_core(), STAY, true, true, cx);
            let pending_watch = cx.background_spawn(async move {
                let _ = hold_rx.recv().await;
                None
            });
            spawn_event_loop(pending_watch, rx, None, cx);
        });
        assert_eq!(state(cx), (true, false, false));
        tx.try_send(Event::Ask(Ask::Cool)).unwrap();
        cx.run_until_parked();
        assert_eq!(
            state(cx),
            (false, false, false),
            "Event::Ask must be processed immediately even while watch_colours is still pending"
        );
    }
}
