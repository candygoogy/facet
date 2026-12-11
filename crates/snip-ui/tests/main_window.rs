//! The main window, headless: Home and Settings in one window, the turn between them and the
//! window's size for each. GPUI's test platform draws no window on the screen; Core is a
//! fake pipe server on a pipe name of the test's own, the settings file a test's own under
//! cargo's target folder.

// A test program: unwrapping is how it reports failure.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui::{Entity, Modifiers, Pixels, Size, TestAppContext, VisualTestContext, px, size};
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
    let (server, pipe) = fake_core();
    let path = settings_file(tag);
    let link: std::sync::Arc<dyn CoreLink> =
        std::sync::Arc::new(TestLink(CoreClient::on_pipe(pipe)));
    let first = store(&path);
    let (view, cx) = cx.add_window_view(|window, cx| {
        let load = path.clone();
        MainWindow::new(link, first, move || store(&load), open, window, cx)
    });
    cx.update(|_, cx| cx.set_reduce_motion(false));
    cx.simulate_resize(View::of(open).design_size());
    draw(cx);
    (view, cx, server)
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

/// Home's gear turns the same window to Settings; the back button, Esc and
/// Alt+Left turn it back.
#[gpui::test]
fn the_gear_turns_the_same_window_to_settings_and_back(cx: &mut TestAppContext) {
    let (main, cx, _core) = open(cx, "gear", Open::Home);
    let windows = cx.update(|_, cx| cx.windows().len());
    assert!(present(cx, home::MORE_SELECTOR.into()));

    click(cx, home::SETTINGS_SELECTOR.into());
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

/// The integrated 32-DIP WinUI 3 title bar hosts Home's compact `32×28` `…` utility button
/// centred on the same `y = 16.0` axis as the flush `46×32` caption buttons (while Home's 44-DIP
/// command bar sits inside the unified sheet below), hosts Settings' `40×28` Back button, and
/// stays fixed at `y = 0` throughout the drill-in turn.
#[gpui::test]
fn integrated_title_bar_stays_fixed_across_home_and_settings(cx: &mut TestAppContext) {
    use snip_ui::widgets::title_bar::{
        CAPTION_BUTTON_HEIGHT, CAPTION_CLOSE_SELECTOR, CAPTION_MAX_SELECTOR, CAPTION_MIN_SELECTOR,
        NAV_BUTTON_HEIGHT, NAV_BUTTON_WIDTH, TITLE_BAR_HEIGHT, TITLE_BAR_SELECTOR, TRAILING_GAP,
    };

    let (main, cx, _core) = open(cx, "titlebar", Open::Home);
    let bar = cx
        .debug_bounds(TITLE_BAR_SELECTOR)
        .expect("Home integrated title bar");
    assert_eq!(f32::from(bar.top()), 0.0);
    assert_eq!(f32::from(bar.size.height), TITLE_BAR_HEIGHT);
    assert_eq!(TITLE_BAR_HEIGHT, 32.0);
    let more_btn = cx
        .debug_bounds(home::MORE_SELECTOR)
        .expect("More in title bar");
    assert_eq!(f32::from(more_btn.size.width), 32.0);
    assert_eq!(f32::from(more_btn.size.height), 28.0);
    assert_eq!(
        f32::from(more_btn.center().y),
        16.0,
        "More aligns on single y = 16.0 optical axis: {more_btn:?}"
    );
    assert!(
        f32::from(more_btn.bottom()) <= TITLE_BAR_HEIGHT,
        "Home's compact More button sits in the 32-DIP title bar: {more_btn:?}"
    );
    let min_cap = cx
        .debug_bounds(CAPTION_MIN_SELECTOR)
        .expect("Minimize caption button");
    assert_eq!(
        f32::from(min_cap.left() - more_btn.right()),
        TRAILING_GAP,
        "4-DIP drag gap between More and Minimize"
    );
    assert_eq!(
        more_btn.center().y,
        min_cap.center().y,
        "More and Minimize share exact vertical centerline"
    );
    let new_btn = cx.debug_bounds(home::NEW_SELECTOR).expect("New button");
    assert!(
        f32::from(new_btn.top()) >= TITLE_BAR_HEIGHT,
        "Home command bar sits calmly below the 32-DIP title bar: {new_btn:?}"
    );
    for sel in [
        CAPTION_MIN_SELECTOR,
        CAPTION_MAX_SELECTOR,
        CAPTION_CLOSE_SELECTOR,
    ] {
        let cap = cx.debug_bounds(sel).expect("caption button");
        assert_eq!(f32::from(cap.top()), 0.0, "{sel} pinned flush to top");
        assert_eq!(
            f32::from(cap.bottom()),
            TITLE_BAR_HEIGHT,
            "{sel} flush top-to-bottom with zero notch"
        );
        assert_eq!(f32::from(cap.size.height), CAPTION_BUTTON_HEIGHT);
        assert_eq!(f32::from(cap.center().y), 16.0);
    }

    // Turn to Settings: mid-drill, the title bar stays fixed at y=0, height 32, hosting Back 40×28.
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
    assert_eq!(f32::from(back.top()), 2.0);
    assert_eq!(f32::from(back.center().y), 16.0);
    assert!(
        f32::from(back.bottom()) <= TITLE_BAR_HEIGHT,
        "Back lives in the title bar, not the sidebar: {back:?}"
    );
    settle(cx);
}

/// A turn animates the views and title bar while resizing the window in a single clean step
/// (zero per-frame `SetWindowPos` / `ResizeBuffers` churn); with Windows' animation effects
/// off it is over at once.
#[gpui::test]
fn a_turn_animates_and_is_immediate_with_reduced_motion(cx: &mut TestAppContext) {
    let (main, cx, _core) = open(cx, "motion", Open::Home);
    assert_eq!(cx.update(|_, cx| main.read(cx).resize_count()), 0);

    cx.update(|window, cx| main.update(cx, |m, cx| m.show(View::Settings, window, cx)));
    assert!(cx.update(|_, cx| main.read(cx).turning()), "the turn runs");
    assert_eq!(
        cx.update(|_, cx| main.read(cx).resize_count()),
        1,
        "single resize issued at turn start"
    );
    assert_eq!(window_size(cx), View::Settings.design_size());
    cx.executor().advance_clock(Duration::from_millis(100));
    draw(cx);
    assert!(
        cx.update(|_, cx| main.read(cx).turning()),
        "internal drill still animating at 100 ms"
    );
    assert_eq!(
        cx.update(|_, cx| main.read(cx).resize_count()),
        1,
        "zero extra resizes during the 250 ms turn"
    );
    assert_eq!(window_size(cx), View::Settings.design_size());
    settle(cx);
    assert!(!cx.update(|_, cx| main.read(cx).turning()), "over");
    assert_eq!(cx.update(|_, cx| main.read(cx).resize_count()), 1);
    assert_eq!(window_size(cx), View::Settings.design_size());

    cx.update(|_, cx| cx.set_reduce_motion(true));
    cx.update(|window, cx| main.update(cx, |m, cx| m.show(View::Home, window, cx)));
    assert!(!cx.update(|_, cx| main.read(cx).turning()), "nothing runs");
    assert_eq!(cx.update(|_, cx| main.read(cx).resize_count()), 2);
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

fn pose(opacity: f32, offset_y: f32) -> Pose {
    Pose { opacity, offset_y }
}

fn close(a: Pose, b: Pose) -> bool {
    (a.opacity - b.opacity).abs() < 1e-3 && (a.offset_y - b.offset_y).abs() < 1e-3
}

/// The drill's poses, timings, and interruption continuity: zero layout-inset scale squeezing,
/// finite-velocity launch on `open_at` (250 ms), brisk 90 ms accelerate dissolve, tight 14 ms
/// cascade landing at 250 ms, and C0-continuous mid-flight reversal.
#[test]
fn the_drill_follows_fluent_timings() {
    let ms = Duration::from_millis;
    let start = drill::entering(Drill::In, ms(0));
    assert!(close(start, pose(0.0, 0.0)), "{start:?}");
    // First 240 Hz frame (4 ms): finite initial slope avoids a violent 15-35 % jump.
    let frame1 = drill::entering(Drill::In, ms(4));
    assert!(
        frame1.opacity > 0.0 && frame1.opacity < 0.05,
        "smooth launch at 4 ms: {frame1:?}"
    );
    let early = drill::entering(Drill::In, ms(62));
    assert!(
        early.opacity > 0.5,
        "open curve past half at 62 ms: {early:?}"
    );
    assert_eq!(
        early.offset_y, 0.0,
        "Settings shell stays flush with TitleBar"
    );
    assert!(close(drill::entering(Drill::In, ms(250)), Pose::REST));

    let going = drill::leaving(Drill::In, ms(45)).unwrap();
    assert!(going.opacity > 0.5, "accelerate at halfway: {going:?}");
    assert_eq!(drill::leaving(Drill::In, ms(90)), None, "gone at 90 ms");

    let back = drill::entering(Drill::Out, ms(0));
    assert!(close(back, pose(0.0, drill::SLIDE_Y)), "{back:?}");
    assert!(close(drill::entering(Drill::Out, ms(250)), Pose::REST));
    let away = drill::leaving(Drill::Out, ms(45)).unwrap();
    assert!(away.opacity > 0.5 && away.offset_y == 0.0, "{away:?}");

    // Stagger: 14 ms step, 6 items, 180 ms span -> lands at 250 ms (ENTER).
    assert_eq!(drill::stagger_end(), drill::ENTER);
    let at = |ix, t| drill::stagger(ix, ms(t));
    assert_eq!(at(0, 0).0, 0.0);
    assert_eq!(
        at(1, 13),
        (0.0, drill::STAGGER_RISE),
        "the second waits 14 ms"
    );
    assert!(at(1, 35).0 > 0.0 && at(1, 35).1 < drill::STAGGER_RISE);
    assert_eq!(at(5, 69).0, 0.0, "the sixth waits 70 ms");
    for t in [0, 90, 180, 240] {
        assert_eq!(at(5, t), at(20, t), "the rest come with the sixth");
    }
    for ix in [0, 5, 20] {
        let (opacity, rise) = drill::stagger(ix, drill::stagger_end());
        assert!((opacity - 1.0).abs() < 1e-3 && rise.abs() < 1e-3, "settled");
    }

    // Mid-flight interruption continuity: reversing from partial opacity / title progress
    // starts at the exact live value without jumping to 0 or 1.
    let mid_in = drill::entering_from(Drill::Out, 0.34, ms(0));
    assert!((mid_in.opacity - 0.34).abs() < 1e-4, "{mid_in:?}");
    let mid_out = drill::leaving_from(Drill::Out, 0.62, ms(0)).unwrap();
    assert!((mid_out.opacity - 0.62).abs() < 1e-4, "{mid_out:?}");
    let mid_title = drill::title_progress(Drill::Out, 0.62, ms(0));
    assert!((mid_title - 0.62).abs() < 1e-4, "{mid_title}");
    let t_span = drill::title_span(Drill::Out, 0.80);
    assert!(
        t_span > drill::enter_span(0.60),
        "title_span ({t_span:?}) outlasts shorter enter_span"
    );
    assert_eq!(drill::title_progress(Drill::Out, 0.80, t_span), 0.0);
    assert_eq!(drill::title_progress(Drill::Out, 0.62, ms(250)), 0.0);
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

/// Settings cards hold their settled 1000-DIP layout width and single-row height throughout the
/// entire Home -> Settings turn (even before `WM_SIZE` lands) with exactly one window resize.
#[gpui::test]
fn settings_cards_never_rewrap_during_home_to_settings_glide(cx: &mut TestAppContext) {
    let (main, cx, _core) = open(cx, "no-rewrap", Open::Home);
    cx.update(|window, cx| main.update(cx, |m, cx| m.show(View::Settings, window, cx)));
    assert_eq!(cx.update(|_, cx| main.read(cx).resize_count()), 1);

    let summary_sel = leak(setting_selector("general.summary"));
    let mut widths = Vec::new();
    let mut heights = Vec::new();
    // Draw frame 0 before simulating WM_SIZE to confirm locked view_box prevents pre-resize wrap.
    draw(cx);
    let pre_resize = cx
        .debug_bounds(summary_sel)
        .expect("pre-resize summary card");
    widths.push(f32::from(pre_resize.size.width));
    heights.push(f32::from(pre_resize.size.height));

    let target_size = window_size(cx);
    assert_eq!(target_size, View::Settings.design_size());
    cx.simulate_resize(target_size);
    for step_ms in [16_u64, 44, 60, 80, 70] {
        cx.executor().advance_clock(Duration::from_millis(step_ms));
        draw(cx);
        assert_eq!(cx.update(|_, cx| main.read(cx).resize_count()), 1);
        let b = cx.debug_bounds(summary_sel).expect("General summary card");
        widths.push(f32::from(b.size.width));
        heights.push(f32::from(b.size.height));
    }
    settle(cx);
    let final_size = window_size(cx);
    assert_eq!(final_size, View::Settings.design_size());
    cx.simulate_resize(final_size);
    draw(cx);
    let settled = cx
        .debug_bounds(summary_sel)
        .expect("settled General summary card");
    let settled_w = f32::from(settled.size.width);
    let settled_h = f32::from(settled.size.height);

    for (ix, (w, h)) in widths.into_iter().zip(heights).enumerate() {
        assert!(
            (w - settled_w).abs() < 0.05,
            "frame {ix}: Settings summary width {w} != settled {settled_w} (rewrapped!)"
        );
        assert!(
            (h - settled_h).abs() < 0.05,
            "frame {ix}: Settings summary height {h} != settled {settled_h} (wrapped to 2 rows!)"
        );
    }
}

/// The unified 32-DIP TitleBar morphs continuously across Home <-> Settings and reverses
/// smoothly mid-flight (Esc or Back click) without jumping in progress or corrupting saved
/// view sizes, resizing once per turn and requesting zero frames once settled.
#[gpui::test]
fn title_bar_morphs_continuously_and_reverses_mid_flight(cx: &mut TestAppContext) {
    let (main, cx, _core) = open(cx, "mid-flight", Open::Home);
    let morph = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            let now = cx.background_executor().now();
            main.read(cx).title_morph_at(now, cx.reduce_motion())
        })
    };
    assert_eq!(morph(cx), 0.0);

    // Begin Home -> Settings.
    cx.update(|window, cx| main.update(cx, |m, cx| m.show(View::Settings, window, cx)));
    cx.executor().advance_clock(Duration::from_millis(65));
    draw(cx);
    let mid_t = morph(cx);
    assert!(mid_t > 0.3 && mid_t < 0.85, "title bar mid-morph: {mid_t}");
    assert_eq!(
        window_size(cx),
        View::Settings.design_size(),
        "window resized once to Settings target"
    );
    assert_eq!(cx.update(|_, cx| main.read(cx).resize_count()), 1);

    // Interrupt mid-flight with Escape!
    cx.simulate_keystrokes("escape");
    assert_eq!(view(cx, &main), View::Home);
    let rev_t0 = morph(cx);
    assert!(
        (rev_t0 - mid_t).abs() < 1e-3,
        "reversal starts continuously at {mid_t}, got {rev_t0}"
    );
    assert_eq!(
        cx.update(|_, cx| main.read(cx).size_for(View::Settings)),
        View::Settings.design_size(),
        "mid-turn interruption preserves Settings size"
    );
    assert_eq!(window_size(cx), View::Home.design_size());
    assert_eq!(cx.update(|_, cx| main.read(cx).resize_count()), 2);
    draw(cx);

    cx.executor().advance_clock(Duration::from_millis(40));
    draw(cx);
    let rev_t1 = morph(cx);
    assert!(
        rev_t1 > 0.0 && rev_t1 < rev_t0,
        "title morph glides smoothly back towards Home: {rev_t1} < {rev_t0}"
    );

    // Past enter_span (~130 ms) while title_span (~150 ms) is still finishing, Turn keeps
    // sampling smoothly rather than snapping the title bar's tail early.
    cx.executor().advance_clock(Duration::from_millis(95));
    draw(cx);
    let tail_t = morph(cx);
    assert!(
        tail_t > 0.0 && tail_t < 0.08,
        "reversal tail keeps morphing smoothly past enter_span: {tail_t}"
    );

    settle(cx);
    assert_eq!(morph(cx), 0.0);
    assert_eq!(window_size(cx), View::Home.design_size());
    assert!(!cx.update(|_, cx| main.read(cx).turning()));
    // Drain callbacks queued while the turn was finishing (and the window's one-time making
    // of Settings ahead, two frames long), draw at rest, and confirm idle.
    cx.update(|window, cx| {
        for _ in 0..4 {
            let _ = window.simulate_next_frame(cx);
        }
    });
    cx.run_until_parked();
    draw(cx);
    assert_eq!(
        cx.update(|window, cx| window.simulate_next_frame(cx)),
        0,
        "zero per-frame work once settled"
    );

    // Mid-morph Back button click + double reversal back into Settings + reduced-motion snap.
    cx.update(|window, cx| main.update(cx, |m, cx| m.show(View::Settings, window, cx)));
    cx.executor().advance_clock(Duration::from_millis(80));
    draw(cx);
    let t_before_back = morph(cx);
    assert!(t_before_back > 0.4 && t_before_back < 0.95);
    click(cx, BACK_SELECTOR.into());
    assert_eq!(view(cx, &main), View::Home);
    cx.executor().advance_clock(Duration::from_millis(35));
    draw(cx);
    let t_mid_out = morph(cx);
    assert!(t_mid_out > 0.05 && t_mid_out < t_before_back);
    cx.update(|window, cx| main.update(cx, |m, cx| m.show(View::Settings, window, cx)));
    assert!(
        (morph(cx) - t_mid_out).abs() < 1e-3,
        "double reversal stays continuous at {t_mid_out}"
    );
    settle(cx);
    assert_eq!(morph(cx), 1.0);
    assert_eq!(window_size(cx), View::Settings.design_size());

    cx.update(|_, cx| cx.set_reduce_motion(true));
    cx.update(|window, cx| main.update(cx, |m, cx| m.show(View::Home, window, cx)));
    assert_eq!(morph(cx), 0.0, "reduced motion snaps title morph instantly");
}

/// Drilling from Home into Settings immediately pauses Home's 64 ms stage march timer so
/// Settings receives zero background wakeups during the dissolve or while active, and resumes
/// cleanly when returning to Home.
#[gpui::test]
fn home_scene_stops_ticking_while_settings_is_shown(cx: &mut TestAppContext) {
    let (main, cx, _core) = open(cx, "scene-pause", Open::Home);
    let home = cx.update(|_, cx| main.read(cx).home_view().unwrap());
    assert!(
        cx.update(|_, cx| home.read(cx).scene_ticking(cx)),
        "scene marches while Home is shown"
    );

    cx.update(|window, cx| main.update(cx, |m, cx| m.show(View::Settings, window, cx)));
    assert!(
        !cx.update(|_, cx| home.read(cx).scene_ticking(cx)),
        "scene stops immediately when leaving Home"
    );

    // Even during Home's 90 ms dissolve with pointer motion over the window, scene stays paused.
    cx.executor().advance_clock(Duration::from_millis(45));
    draw(cx);
    cx.simulate_mouse_move(gpui::point(px(120.0), px(120.0)), None, Modifiers::none());
    draw(cx);
    assert!(
        !cx.update(|_, cx| home.read(cx).scene_ticking(cx)),
        "scene must not restart during dissolve or pointer moves in Settings"
    );

    settle(cx);
    cx.simulate_mouse_move(gpui::point(px(300.0), px(200.0)), None, Modifiers::none());
    draw(cx);
    assert!(!cx.update(|_, cx| home.read(cx).scene_ticking(cx)));

    // Returning to Home resumes the march timer cleanly.
    cx.update(|window, cx| main.update(cx, |m, cx| m.show(View::Home, window, cx)));
    assert!(
        cx.update(|_, cx| home.read(cx).scene_ticking(cx)),
        "scene resumes when Home returns"
    );
}

/// Settings is made ahead, in a turn of its own once Home's first frame is on the screen, so
/// the first turn to it only animates; it then shows as a second turn would.
#[gpui::test]
fn settings_is_made_once_homes_first_frame_is_shown(cx: &mut TestAppContext) {
    let (main, cx, _core) = open(cx, "ahead", Open::Home);
    let next_frame = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            window.simulate_next_frame(cx);
        });
        cx.run_until_parked();
    };
    let made =
        |cx: &mut VisualTestContext| cx.update(|_, cx| main.read(cx).settings_view().is_some());
    assert!(!made(cx), "not inside the first frame");
    next_frame(cx);
    assert!(!made(cx), "not before the first frame is presented");
    next_frame(cx);
    assert!(made(cx), "made once the second frame has begun");

    click(cx, home::SETTINGS_SELECTOR.into());
    settle(cx);
    assert_eq!(view(cx, &main), View::Settings);
    assert!(present(cx, nav_selector(Page::General)));
}
