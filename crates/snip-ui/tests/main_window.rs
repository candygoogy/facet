//! The main window, headless: Home and Settings in one window, the turn between them and the
//! window's size for each. GPUI's test platform draws no window on the screen; Core is a
//! fake pipe server on a pipe name of the test's own, the settings file a test's own under
//! cargo's target folder.

// A test program: unwrapping is how it reports failure.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui::{
    AppContext as _, Entity, Modifiers, Pixels, Size, TestAppContext, VisualTestContext, px, size,
};
use gpui_component::Root;
use snip_ipc::{Always, IpcError, Reply, Request, Server};
use snip_ui::client::{CoreClient, CoreLink, SettingsStore, Tell};
use snip_ui::main_window::{MainWindow, View};
use snip_ui::settings::{BACK_SELECTOR, nav_selector, page_selector, setting_selector};
use snip_ui::widgets::drill::{self, Drill, Pose};
use snip_ui::{Open, Page, home};

/// A pipe name nobody else uses: this process, the time and a counter.
fn random_name() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!(
        r"\\.\pipe\snip-ui-main-test-{}-{nanos}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// A fake Core: answers `Status` (not paused) and everything else with `Ok`.
fn fake_core() -> (Server, String) {
    let pipe = random_name();
    let server = Server::listen(&pipe, |r| match r {
        Request::Status => Reply::Status {
            paused: false,
            recording: false,
            hook_alive: true,
            version: "test".into(),
            always: Always::Off,
            failed_shortcuts: vec![],
            first_run_done: true,
        },
        _ => Reply::Ok,
    })
    .unwrap();
    (server, pipe)
}

/// snip-ui's client on the fake's pipe; "starting" Core only asks whether it answers.
struct TestLink(CoreClient);

impl CoreLink for TestLink {
    fn send(&self, request: Request) -> Result<Reply, IpcError> {
        self.0.send(request)
    }

    fn start_if_needed(&self) -> bool {
        self.0.status().is_some()
    }
}

/// Telling Core nothing.
struct Quiet;

impl Tell for Quiet {
    fn tell(&self, _: Request) {}
}

/// A settings file of the test's own beside the test program.
fn settings_file(tag: &str) -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let dir = exe.parent().unwrap().join(format!("snip-ui-main-{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("settings.toml");
    std::fs::write(&path, "# test settings\n").unwrap();
    path
}

fn store(path: &Path) -> SettingsStore {
    SettingsStore::open(Some(path.to_owned()), Box::new(Quiet))
}

/// The main window at the view `open` asks for, at that view's size, first frame drawn;
/// animations on, as on a PC with Windows' animation effects on.
fn open<'a>(
    cx: &'a mut TestAppContext,
    tag: &str,
    open: Open,
) -> (Entity<MainWindow>, &'a mut VisualTestContext, Server) {
    cx.update(gpui_component::init);
    let (server, pipe) = fake_core();
    let path = settings_file(tag);
    let link: std::sync::Arc<dyn CoreLink> =
        std::sync::Arc::new(TestLink(CoreClient::on_pipe(pipe)));
    let first = store(&path);
    let mut view = None;
    let (_, cx) = cx.add_window_view(|window, cx| {
        let load = path.clone();
        let main =
            cx.new(|cx| MainWindow::new(link, first, move || store(&load), open, window, cx));
        view = Some(main.clone());
        Root::new(main, window, cx)
    });
    cx.update(|_, cx| cx.set_reduce_motion(false));
    cx.simulate_resize(View::of(open).design_size());
    draw(cx);
    (view.unwrap(), cx, server)
}

fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
}

/// Lets every turn and glide run out.
fn settle(cx: &mut VisualTestContext) {
    cx.executor().advance_clock(Duration::from_millis(400));
    draw(cx);
    draw(cx);
}

fn leak(name: String) -> &'static str {
    Box::leak(name.into_boxed_str())
}

fn present(cx: &mut VisualTestContext, selector: String) -> bool {
    cx.debug_bounds(leak(selector)).is_some()
}

fn click(cx: &mut VisualTestContext, selector: String) {
    let bounds = cx
        .debug_bounds(leak(selector.clone()))
        .unwrap_or_else(|| panic!("no {selector} in the window"));
    cx.simulate_click(bounds.center(), Modifiers::default());
    draw(cx);
}

fn view(cx: &mut VisualTestContext, main: &Entity<MainWindow>) -> View {
    cx.update(|_, cx| main.read(cx).view())
}

fn window_size(cx: &mut VisualTestContext) -> Size<Pixels> {
    cx.update(|window, _| window.bounds().size)
}

/// Home's "…" → Settings turns the same window to Settings; the back button, Esc and
/// Alt+Left turn it back.
#[gpui::test]
fn the_more_menu_turns_the_same_window_to_settings_and_back(cx: &mut TestAppContext) {
    let (main, cx, _core) = open(cx, "more", Open::Home);
    let windows = cx.update(|_, cx| cx.windows().len());
    assert!(present(cx, home::MORE_SELECTOR.into()));

    click(cx, home::MORE_SELECTOR.into());
    // The menu has the focus: up wraps to its last item, Quit Facet; Settings is above it.
    cx.simulate_keystrokes("up up enter");
    draw(cx);
    settle(cx);
    assert_eq!(view(cx, &main), View::Settings);
    assert_eq!(
        cx.update(|_, cx| cx.windows().len()),
        windows,
        "no new window"
    );
    assert!(present(cx, nav_selector(Page::General)));
    assert!(!present(cx, home::MORE_SELECTOR.into()), "Home has gone");
    assert_eq!(cx.window_title().as_deref(), Some("Facet Settings"));

    click(cx, BACK_SELECTOR.into());
    settle(cx);
    assert_eq!(view(cx, &main), View::Home);
    assert!(present(cx, home::MORE_SELECTOR.into()));
    assert_eq!(cx.window_title().as_deref(), Some("Facet"));

    for back in ["escape", "alt-left"] {
        cx.update(|window, cx| main.update(cx, |m, cx| m.show(View::Settings, window, cx)));
        settle(cx);
        assert_eq!(view(cx, &main), View::Settings);
        cx.simulate_keystrokes(back);
        settle(cx);
        assert_eq!(view(cx, &main), View::Home, "{back} goes back");
    }
}

/// Entering Settings puts the focus on its page's item in the navigation; coming back puts
/// it on Home's "…" button.
#[gpui::test]
fn the_focus_follows_the_turn(cx: &mut TestAppContext) {
    let (main, cx, _core) = open(cx, "focus", Open::Home);
    cx.update(|window, cx| main.update(cx, |m, cx| m.show(View::Settings, window, cx)));
    settle(cx);
    // The arrows move from the focused item: General's.
    cx.simulate_keystrokes("down");
    draw(cx);
    assert!(
        present(cx, page_selector(Page::Shortcuts)),
        "the focus was on General"
    );

    cx.simulate_keystrokes("escape");
    settle(cx);
    assert_eq!(view(cx, &main), View::Home);
    cx.simulate_keystrokes("enter");
    settle(cx);
    assert!(
        present(cx, home::SHORTCUTS_SELECTOR.into()),
        "Enter opened the … menu: the focus was on it"
    );
}

/// Esc closes an open drop-down first; only the next one goes back.
#[gpui::test]
fn escape_closes_an_open_list_before_going_back(cx: &mut TestAppContext) {
    let (main, cx, _core) = open(cx, "escape", Open::Settings(Some(Page::Screenshots)));
    let list = format!("{}-list", setting_selector("screenshots.mode"));
    click(cx, setting_selector("screenshots.mode"));
    settle(cx);
    assert!(present(cx, list.clone()), "the list is open");

    cx.simulate_keystrokes("escape");
    settle(cx);
    assert!(!present(cx, list), "the list closed");
    assert_eq!(view(cx, &main), View::Settings, "still in Settings");

    cx.simulate_keystrokes("escape");
    settle(cx);
    assert_eq!(view(cx, &main), View::Home);
}

/// The tray's or Start menu's words with the window open turn it, never open another; with
/// nothing open, `settings` opens the window on Settings, and back shows Home in it.
#[gpui::test]
fn the_settings_word_turns_the_open_window(cx: &mut TestAppContext) {
    let (main, cx, _core) = open(cx, "word", Open::Settings(None));
    assert_eq!(view(cx, &main), View::Settings);
    assert_eq!(cx.window_title().as_deref(), Some("Facet Settings"));
    assert!(
        !present(cx, home::MORE_SELECTOR.into()),
        "Home is made later"
    );

    click(cx, BACK_SELECTOR.into());
    settle(cx);
    assert_eq!(view(cx, &main), View::Home);
    assert!(
        present(cx, home::MORE_SELECTOR.into()),
        "Home, in the same window"
    );

    let windows = cx.update(|_, cx| cx.windows().len());
    cx.update(|window, cx| {
        main.update(cx, |m, cx| {
            m.go(Open::Settings(Some(Page::About)), window, cx);
        });
    });
    settle(cx);
    assert_eq!(view(cx, &main), View::Settings);
    assert!(
        present(cx, page_selector(Page::About)),
        "at the page asked for"
    );
    cx.update(|window, cx| main.update(cx, |m, cx| m.go(Open::Home, window, cx)));
    settle(cx);
    assert_eq!(view(cx, &main), View::Home);
    assert_eq!(
        cx.update(|_, cx| cx.windows().len()),
        windows,
        "never two windows"
    );
}

/// The integrated 38-DIP WinUI 3 title bar hosts Home's subtle `…` utility button beside the
/// 46×32 top-right caption buttons (while Home's command bar sits calmly below the title bar),
/// hosts Settings' 40×32 Back button, and stays fixed at `y = 0` throughout the drill-in turn.
#[gpui::test]
fn integrated_title_bar_stays_fixed_across_home_and_settings(cx: &mut TestAppContext) {
    use snip_ui::widgets::title_bar::{
        CAPTION_BUTTON_HEIGHT, CAPTION_CLOSE_SELECTOR, CAPTION_MAX_SELECTOR, CAPTION_MIN_SELECTOR,
        NAV_BUTTON_HEIGHT, NAV_BUTTON_WIDTH, TITLE_BAR_HEIGHT, TITLE_BAR_SELECTOR,
    };

    let (main, cx, _core) = open(cx, "titlebar", Open::Home);
    let bar = cx
        .debug_bounds(TITLE_BAR_SELECTOR)
        .expect("Home integrated title bar");
    assert_eq!(f32::from(bar.top()), 0.0);
    assert_eq!(f32::from(bar.size.height), TITLE_BAR_HEIGHT);
    assert_eq!(TITLE_BAR_HEIGHT, 38.0);
    let more_btn = cx
        .debug_bounds(home::MORE_SELECTOR)
        .expect("More in title bar");
    assert!(
        f32::from(more_btn.bottom()) <= TITLE_BAR_HEIGHT,
        "Home's subtle More button sits in the 38-DIP title bar: {more_btn:?}"
    );
    let new_btn = cx.debug_bounds(home::NEW_SELECTOR).expect("New button");
    assert!(
        f32::from(new_btn.top()) >= TITLE_BAR_HEIGHT,
        "Home command bar sits calmly below the 38-DIP title bar: {new_btn:?}"
    );
    for sel in [
        CAPTION_MIN_SELECTOR,
        CAPTION_MAX_SELECTOR,
        CAPTION_CLOSE_SELECTOR,
    ] {
        let cap = cx.debug_bounds(sel).expect("caption button");
        assert_eq!(f32::from(cap.top()), 0.0, "{sel} pinned flush to top");
        assert_eq!(f32::from(cap.size.height), CAPTION_BUTTON_HEIGHT);
    }

    // Turn to Settings: mid-drill, the title bar stays fixed at y=0, height 38, hosting Back 40×32.
    cx.update(|window, cx| main.update(cx, |m, cx| m.show(View::Settings, window, cx)));
    cx.executor().advance_clock(Duration::from_millis(80));
    draw(cx);
    let mid_bar = cx
        .debug_bounds(TITLE_BAR_SELECTOR)
        .expect("Settings title bar mid-drill");
    assert_eq!(f32::from(mid_bar.top()), 0.0);
    assert_eq!(f32::from(mid_bar.size.height), TITLE_BAR_HEIGHT);
    let back = cx.debug_bounds(BACK_SELECTOR).expect("Back in title bar");
    assert_eq!(f32::from(back.size.width), NAV_BUTTON_WIDTH);
    assert_eq!(f32::from(back.size.height), NAV_BUTTON_HEIGHT);
    assert!(
        f32::from(back.bottom()) <= TITLE_BAR_HEIGHT,
        "Back lives in the title bar, not the sidebar: {back:?}"
    );
    settle(cx);
}

/// A turn fades and slides the views and glides the window's size; with Windows' animation
/// effects off it is over at once.
#[gpui::test]
fn a_turn_animates_and_is_immediate_with_reduced_motion(cx: &mut TestAppContext) {
    let (main, cx, _core) = open(cx, "motion", Open::Home);
    cx.update(|window, cx| main.update(cx, |m, cx| m.show(View::Settings, window, cx)));
    assert!(cx.update(|_, cx| main.read(cx).turning()), "the turn runs");
    cx.executor().advance_clock(Duration::from_millis(100));
    draw(cx);
    let mid = window_size(cx);
    assert!(
        mid.width > px(660.0) && mid.width < px(1000.0),
        "the window glides: {mid:?}"
    );
    settle(cx);
    assert!(!cx.update(|_, cx| main.read(cx).turning()), "over");
    assert_eq!(window_size(cx), View::Settings.design_size());

    cx.update(|_, cx| cx.set_reduce_motion(true));
    cx.update(|window, cx| main.update(cx, |m, cx| m.show(View::Home, window, cx)));
    assert!(!cx.update(|_, cx| main.read(cx).turning()), "nothing runs");
    assert_eq!(window_size(cx), View::Home.design_size(), "sized at once");
}

/// Each view takes its own size, and keeps the one the user gave it.
#[gpui::test]
fn each_view_keeps_its_own_size(cx: &mut TestAppContext) {
    let (main, cx, _core) = open(cx, "sizes", Open::Home);
    assert_eq!(
        View::Home.design_size(),
        size(px(660.0), px(home::HOME_HEIGHT))
    );
    assert_eq!(View::Settings.design_size(), size(px(1000.0), px(700.0)));

    cx.update(|window, cx| main.update(cx, |m, cx| m.show(View::Settings, window, cx)));
    settle(cx);
    assert_eq!(window_size(cx), size(px(1000.0), px(700.0)));

    // The user makes Settings smaller.
    let chosen = size(px(820.0), px(600.0));
    cx.simulate_resize(chosen);
    draw(cx);
    cx.update(|window, cx| main.update(cx, |m, cx| m.show(View::Home, window, cx)));
    settle(cx);
    assert_eq!(window_size(cx), View::Home.design_size());
    assert_eq!(
        cx.update(|_, cx| main.read(cx).size_for(View::Settings)),
        chosen
    );

    cx.update(|window, cx| main.update(cx, |m, cx| m.show(View::Settings, window, cx)));
    settle(cx);
    assert_eq!(window_size(cx), chosen, "Settings as the user left it");
}

fn pose(opacity: f32, scale: f32) -> Pose {
    Pose { opacity, scale }
}

fn close(a: Pose, b: Pose) -> bool {
    (a.opacity - b.opacity).abs() < 1e-3 && (a.scale - b.scale).abs() < 1e-3
}

/// The drill's poses at a few moments: going in, Settings grows from 0.96 as it fades in
/// (250 ms on decelerate: most of the way there early) and Home grows on to 1.04 as it fades
/// out (100 ms on accelerate: slow at first); coming back is the reverse. The stagger starts
/// each item 20 ms after the one before, the eighth on together.
#[test]
fn the_drill_follows_fluent_timings() {
    let ms = Duration::from_millis;
    let start = drill::entering(Drill::In, ms(0));
    assert!(close(start, pose(0.0, 0.96)), "{start:?}");
    let early = drill::entering(Drill::In, ms(62));
    assert!(early.opacity > 0.5, "decelerate: {early:?}");
    assert!(early.scale > 0.96 && early.scale < 1.0, "{early:?}");
    assert!(close(drill::entering(Drill::In, ms(250)), Pose::REST));
    let going = drill::leaving(Drill::In, ms(50)).unwrap();
    assert!(going.opacity > 0.5, "accelerate: {going:?}");
    assert!(going.scale > 1.0 && going.scale < 1.04, "{going:?}");
    assert_eq!(drill::leaving(Drill::In, ms(100)), None, "gone at 100 ms");

    let back = drill::entering(Drill::Out, ms(0));
    assert!(close(back, pose(0.0, 1.04)), "{back:?}");
    let away = drill::leaving(Drill::Out, ms(50)).unwrap();
    assert!(away.scale < 1.0 && away.scale > 0.96, "{away:?}");

    let at = |ix, t| drill::stagger(ix, ms(t));
    assert_eq!(at(0, 0).0, 0.0);
    assert_eq!(
        at(1, 19),
        (0.0, drill::STAGGER_RISE),
        "the second waits 20 ms"
    );
    assert!(at(1, 40).0 > 0.0 && at(1, 40).1 < drill::STAGGER_RISE);
    assert_eq!(at(7, 139).0, 0.0, "the eighth waits 140 ms");
    for t in [0, 150, 250, 380] {
        assert_eq!(at(7, t), at(20, t), "the rest come with the eighth");
    }
    for ix in [0, 7, 20] {
        let (opacity, rise) = drill::stagger(ix, drill::stagger_end());
        assert!((opacity - 1.0).abs() < 1e-3 && rise.abs() < 1e-3, "settled");
    }
}

/// Going in, Settings' navigation and rows rise into place, on each drill in, and the views
/// move only for the turn; with Windows' animation effects off
/// everything is there at once.
#[gpui::test]
fn the_drill_in_staggers_once_and_reduced_motion_jumps(cx: &mut TestAppContext) {
    let (main, cx, _core) = open(cx, "drill", Open::Home);
    cx.update(|window, cx| main.update(cx, |m, cx| m.show(View::Settings, window, cx)));
    let settings = cx.update(|_, cx| main.read(cx).settings_view().unwrap());
    let staggering = |cx: &mut VisualTestContext| cx.update(|_, cx| settings.read(cx).staggering());
    assert!(staggering(cx), "the rows rise in");
    cx.executor().advance_clock(Duration::from_millis(150));
    draw(cx);
    assert!(
        cx.update(|_, cx| main.read(cx).turning()),
        "Settings still settles"
    );
    assert!(staggering(cx));
    settle(cx);
    assert!(
        !cx.update(|_, cx| main.read(cx).turning()) && !staggering(cx),
        "over"
    );

    cx.update(|window, cx| main.update(cx, |m, cx| m.show(View::Home, window, cx)));
    assert!(
        cx.update(|_, cx| main.read(cx).turning()),
        "the drill out runs"
    );
    settle(cx);
    cx.update(|window, cx| {
        main.update(cx, |m, cx| {
            m.go(Open::Settings(Some(Page::Shortcuts)), window, cx)
        });
    });
    assert!(staggering(cx), "each drill in");
    settle(cx);
    cx.update(|window, cx| main.update(cx, |m, cx| m.show(View::Home, window, cx)));
    settle(cx);

    cx.update(|_, cx| cx.set_reduce_motion(true));
    cx.update(|window, cx| main.update(cx, |m, cx| m.show(View::Settings, window, cx)));
    assert!(!cx.update(|_, cx| main.read(cx).turning()), "nothing runs");
    assert!(!staggering(cx), "no stagger");
    draw(cx);
    assert!(present(cx, page_selector(Page::Shortcuts)), "there at once");
}
