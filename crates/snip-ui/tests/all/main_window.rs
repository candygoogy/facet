//! The main window, headless: Home and Settings in one window, the turn between them and the
//! window's size for each. GPUI's test platform draws no window on the screen; Core is a
//! fake pipe server on a pipe name of the test's own, the settings file a test's own under
//! cargo's target folder.

// A test program: unwrapping is how it reports failure.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::Path;
use std::time::Duration;

use gpui::{Entity, Modifiers, Pixels, Size, TestAppContext, VisualTestContext, px, size};
use snip_ipc::{Always, Reply, Request, Server};
use snip_ui::client::SettingsStore;
use snip_ui::main_window::{MainWindow, View};
use snip_ui::settings::{BACK_SELECTOR, nav_selector, page_selector, setting_selector};
use snip_ui::widgets::drill::{self, Drill, Pose};
use snip_ui::{Open, Page, home};

use crate::common::{self, Quiet, draw};

/// A fake Core: answers `Status` (not paused) and everything else with `Ok`.
fn fake_core() -> (Server, String) {
    let pipe = common::random_name("snip-ui-main-test");
    let server = Server::listen(&pipe, |r| match r {
        Request::Status => Reply::Status {
            audio: None,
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
    let (_, path) = common::scratch("main", tag, Some("# test settings\n"));
    let link = common::link(pipe);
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

fn show(cx: &mut VisualTestContext, main: &Entity<MainWindow>, view: View) {
    cx.update(|window, cx| main.update(cx, |m, cx| m.show(view, window, cx)));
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
        show(cx, &main, View::Settings);
        settle(cx);
        assert_eq!(view(cx, &main), View::Settings);
        cx.simulate_keystrokes(back);
        settle(cx);
        assert_eq!(view(cx, &main), View::Home, "{back} goes back");
    }
}

/// Entering Settings puts the focus on its page's item in the navigation; coming back puts
/// it on the gear, Home's only route to Settings.
#[gpui::test]
fn keyboard_focus_returns_to_the_gear(cx: &mut TestAppContext) {
    let (main, cx, _core) = open(cx, "focus", Open::Home);
    click(cx, home::SETTINGS_SELECTOR.into());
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
    crate::home::press(cx, "enter");
    settle(cx);
    assert_eq!(view(cx, &main), View::Settings, "Enter reopened Settings");
}

#[gpui::test]
fn keyboard_tab_leaves_a_list_from_its_field(cx: &mut TestAppContext) {
    cx.update(snip_ui::init_keyboard);
    let (main, cx, _core) = open(cx, "tab-list", Open::Home);
    click(cx, home::DELAY_SELECTOR.into());
    settle(cx);
    let list = format!("{}-list", home::DELAY_SELECTOR);
    assert!(present(cx, list.clone()));
    cx.simulate_keystrokes("down tab");
    settle(cx);
    assert!(!present(cx, list), "Tab left the list open");
    crate::home::press(cx, "enter");
    settle(cx);
    assert_eq!(view(cx, &main), View::Settings, "Tab reached the gear");

    cx.simulate_keystrokes("escape");
    settle(cx);
    click(cx, home::MORE_SELECTOR.into());
    settle(cx);
    assert!(present(cx, home::SHORTCUTS_SELECTOR.into()));
    cx.simulate_keystrokes("shift-tab");
    settle(cx);
    assert!(!present(cx, home::SHORTCUTS_SELECTOR.into()));
    crate::home::press(cx, "enter");
    settle(cx);
    assert_eq!(
        view(cx, &main),
        View::Settings,
        "Shift+Tab reached the gear"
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
    show(cx, &main, View::Settings);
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

    show(cx, &main, View::Settings);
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
    show(cx, &main, View::Home);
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

    show(cx, &main, View::Settings);
    settle(cx);
    assert_eq!(window_size(cx), size(px(1000.0), px(700.0)));

    // The user makes Settings smaller.
    let chosen = size(px(820.0), px(600.0));
    cx.simulate_resize(chosen);
    draw(cx);
    show(cx, &main, View::Home);
    settle(cx);
    assert_eq!(window_size(cx), View::Home.design_size());
    assert_eq!(
        cx.update(|_, cx| main.read(cx).size_for(View::Settings)),
        chosen
    );

    show(cx, &main, View::Settings);
    settle(cx);
    assert_eq!(window_size(cx), chosen, "Settings as the user left it");
}

fn pose(opacity: f32, offset_y: f32) -> Pose {
    Pose { opacity, offset_y }
}

fn close(a: Pose, b: Pose) -> bool {
    (a.opacity - b.opacity).abs() < 1e-3 && (a.offset_y - b.offset_y).abs() < 1e-3
}

/// The turn's poses and timings: the two views cross-fade evenly over 83 ms while the one
/// that comes rises 8 DIPs over 200 ms on the open curve, and the title bar's morph goes on
/// from where it is when turned back.
#[test]
fn the_turn_follows_the_page_rule_timings() {
    let ms = Duration::from_millis;
    let t0 = std::time::Instant::now();
    let turn = drill::Turn::start(None, View::Home, View::Settings, 0.0, t0);
    let at = |d| turn.sample(t0 + d).unwrap();
    let first = at(ms(0));
    assert!(close(first.coming, pose(0.0, drill::RISE)), "{first:?}");
    assert_eq!(first.going, Some((View::Home, Pose::REST)));
    let half = at(Duration::from_micros(41_500));
    assert!((half.coming.opacity - 0.5).abs() < 1e-3, "{half:?}");
    assert!((half.going.unwrap().1.opacity - 0.5).abs() < 1e-3);
    let faded = at(drill::CROSS_FADE);
    assert!(
        faded.going.is_none() && faded.coming.opacity == 1.0,
        "{faded:?}"
    );
    assert!(faded.coming.offset_y > 0.0, "still rising: {faded:?}");
    assert_eq!(drill::RISE, 8.0);
    assert_eq!(drill::RISE_SPAN, ms(200));
    assert_eq!(turn.sample(t0 + drill::RISE_SPAN), None, "over at 200 ms");

    let mid_title = drill::title_progress(Drill::Out, 0.62, ms(0));
    assert!((mid_title - 0.62).abs() < 1e-4, "{mid_title}");
    let t_span = drill::title_span(Drill::Out, 0.80);
    assert_eq!(drill::title_progress(Drill::Out, 0.80, t_span), 0.0);
    assert_eq!(drill::title_progress(Drill::Out, 0.62, ms(250)), 0.0);
}

/// Going in, Settings' navigation and page rise into place together, on each drill in, and
/// the views move only for the turn; with Windows' animation effects off everything is there
/// at once.
#[gpui::test]
fn the_drill_in_rises_once_and_reduced_motion_jumps(cx: &mut TestAppContext) {
    let (main, cx, _core) = open(cx, "drill", Open::Home);
    show(cx, &main, View::Settings);
    let settings = cx.update(|_, cx| main.read(cx).settings_view().unwrap());
    let rising = |cx: &mut VisualTestContext| cx.update(|_, cx| settings.read(cx).rising());
    assert!(rising(cx), "Settings rises in");
    cx.executor().advance_clock(Duration::from_millis(150));
    draw(cx);
    assert!(
        cx.update(|_, cx| main.read(cx).turning()),
        "Settings still settles"
    );
    assert!(rising(cx));
    settle(cx);
    assert!(
        !cx.update(|_, cx| main.read(cx).turning()) && !rising(cx),
        "over"
    );

    show(cx, &main, View::Home);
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
    assert!(rising(cx), "each drill in");
    let now = cx.update(|_, cx| cx.background_executor().now());
    assert_eq!(
        cx.update(|_, cx| settings.read(cx).page_strengths(now)),
        (1.0, 0.0),
        "a page chosen on the way in comes with Settings, not with a page change"
    );
    settle(cx);
    show(cx, &main, View::Home);
    settle(cx);

    cx.update(|_, cx| cx.set_reduce_motion(true));
    show(cx, &main, View::Settings);
    assert!(!cx.update(|_, cx| main.read(cx).turning()), "nothing runs");
    assert!(!rising(cx), "no rise");
    draw(cx);
    assert!(present(cx, page_selector(Page::Shortcuts)), "there at once");
}

/// Settings cards hold their settled 1000-DIP layout width and single-row height throughout the
/// entire Home -> Settings turn (even before `WM_SIZE` lands) with exactly one window resize.
#[gpui::test]
fn settings_cards_never_rewrap_during_home_to_settings_glide(cx: &mut TestAppContext) {
    let (main, cx, _core) = open(cx, "no-rewrap", Open::Home);
    show(cx, &main, View::Settings);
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
    show(cx, &main, View::Settings);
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
    show(cx, &main, View::Settings);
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
    show(cx, &main, View::Settings);
    assert!(
        (morph(cx) - t_mid_out).abs() < 1e-3,
        "double reversal stays continuous at {t_mid_out}"
    );
    settle(cx);
    assert_eq!(morph(cx), 1.0);
    assert_eq!(window_size(cx), View::Settings.design_size());

    cx.update(|_, cx| cx.set_reduce_motion(true));
    show(cx, &main, View::Home);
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

    show(cx, &main, View::Settings);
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
    show(cx, &main, View::Home);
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

/// Frame `n` at `hz`.
fn frames(hz: u32, n: u32) -> Duration {
    Duration::from_secs_f64(f64::from(n) / f64::from(hz))
}

/// Frames asked for once at rest: the frames asked for while it moved run first, then the
/// window is drawn as it is now.
fn idle_frames(cx: &mut VisualTestContext) -> usize {
    let _ = cx.update(|window, cx| window.simulate_next_frame(cx));
    draw(cx);
    cx.update(|window, cx| window.simulate_next_frame(cx))
}

/// The test clock's time.
fn now_of(cx: &mut VisualTestContext) -> std::time::Instant {
    cx.update(|_, cx| cx.background_executor().now())
}

/// One rule for a page change in Settings and for the turn between Home and Settings, at 60
/// and 240 Hz: the two start together and cross-fade, complementary and linear, over 83 ms
/// (no moment where both are faint, no page lingering after), turning back half-way goes on
/// from the strengths on the screen (the page that was coming never brightens again as it
/// goes), and with `pages` (more than two to go to) a third page keeps one page going and
/// nothing redraws once it is over.
fn turns_follow_one_rule(
    cx: &mut VisualTestContext,
    pages: bool,
    strengths: &dyn Fn(&mut VisualTestContext) -> (f32, f32),
    go: &dyn Fn(&mut VisualTestContext, usize),
) {
    for hz in [60_u32, 240] {
        settle(cx);
        go(cx, 1);
        draw(cx);
        assert_eq!(strengths(cx), (0.0, 1.0), "{hz} Hz: they start together");
        for n in 1..=hz / 12 {
            cx.executor().advance_clock(frames(hz, 1));
            draw(cx);
            let (coming, going) = strengths(cx);
            let t = frames(hz, n).as_secs_f32() / 0.083;
            assert!(
                (coming - t.min(1.0)).abs() < 0.02 && (coming + going - 1.0).abs() < 0.01,
                "{hz} Hz frame {n}: linear and complementary: {coming} + {going}"
            );
        }
        settle(cx);
        assert_eq!(strengths(cx), (1.0, 0.0), "{hz} Hz: over");

        // Back half-way: the page that was coming goes from where it was.
        go(cx, 2);
        draw(cx);
        cx.executor().advance_clock(frames(hz, hz / 24));
        draw(cx);
        let (coming, going) = strengths(cx);
        go(cx, 1);
        draw(cx);
        let (back, leaving) = strengths(cx);
        assert!(
            (back - going).abs() < 0.01 && (leaving - coming).abs() < 0.01,
            "{hz} Hz: turned back from {coming}/{going} to {back}/{leaving}"
        );
        cx.executor().advance_clock(frames(hz, 1));
        draw(cx);
        assert!(
            strengths(cx).1 < leaving,
            "{hz} Hz: the page going never brightens"
        );

        if !pages {
            settle(cx);
            go(cx, 0);
            settle(cx);
            continue;
        }
        // A third page half-way: one page goes, the stronger, never brighter.
        settle(cx);
        go(cx, 2);
        draw(cx);
        cx.executor().advance_clock(frames(hz, hz / 30));
        draw(cx);
        let (coming, going) = strengths(cx);
        go(cx, 3);
        draw(cx);
        let (third, leaving) = strengths(cx);
        assert!(
            (leaving - coming.max(going)).abs() < 0.01 && (third + leaving - 1.0).abs() < 0.01,
            "{hz} Hz: third page from {coming}/{going} to {third}/{leaving}"
        );
        settle(cx);
        go(cx, 0);
        settle(cx);
        assert_eq!(
            idle_frames(cx),
            0,
            "{hz} Hz: nothing redraws once it is over"
        );
    }
}

/// Settings' page change follows the turn rule.
#[gpui::test]
fn a_page_change_cross_fades_on_the_turn_rule(cx: &mut TestAppContext) {
    let (main, cx, _core) = open(cx, "page-turn", Open::Settings(None));
    let settings = cx.update(|_, cx| main.read(cx).settings_view().unwrap());
    let pages = [
        Page::General,
        Page::Shortcuts,
        Page::Screenshots,
        Page::Recording,
    ];
    let s2 = settings.clone();
    turns_follow_one_rule(
        cx,
        true,
        &move |cx| {
            let now = now_of(cx);
            cx.update(|_, cx| s2.read(cx).page_strengths(now))
        },
        &move |cx, ix| {
            cx.update(|_, cx| settings.update(cx, |s, cx| s.show_page(pages[ix], cx)));
        },
    );
}

/// The turn between Home and Settings follows the same rule.
#[gpui::test]
fn the_turn_between_home_and_settings_follows_the_page_rule(cx: &mut TestAppContext) {
    let (main, cx, _core) = open(cx, "view-turn", Open::Home);
    let m2 = main.clone();
    turns_follow_one_rule(
        cx,
        false,
        &move |cx| {
            let now = now_of(cx);
            cx.update(|_, cx| m2.read(cx).view_strengths(now))
        },
        &move |cx, ix| {
            let to = if ix % 2 == 1 {
                View::Settings
            } else {
                View::Home
            };
            show(cx, &main, to);
        },
    );
}

/// Windows' "Animation effects" turned off while Home and Settings move (a turn, Settings
/// rising in, a page change): everything goes to its end at once and nothing keeps
/// redrawing; turned on again, nothing replays.
#[gpui::test]
fn animation_effects_turned_off_mid_motion_land_at_once(cx: &mut TestAppContext) {
    let (main, cx, _core) = open(cx, "effects-live", Open::Home);
    // Home's start-up asks for two frames in a row (Settings made ahead, a frame after the
    // first): let them run, so the frames counted below are only the motion's.
    for _ in 0..2 {
        let _ = cx.update(|window, cx| window.simulate_next_frame(cx));
        draw(cx);
    }
    show(cx, &main, View::Settings);
    draw(cx);
    let settings = cx.update(|_, cx| main.read(cx).settings_view().unwrap());
    cx.executor().advance_clock(Duration::from_millis(20));
    draw(cx);
    cx.update(|_, cx| settings.update(cx, |s, cx| s.show_page(Page::Shortcuts, cx)));
    draw(cx);
    cx.executor().advance_clock(Duration::from_millis(10));
    draw(cx);
    let at_rest = |cx: &mut VisualTestContext| {
        let now = now_of(cx);
        cx.update(|_, cx| {
            !main.read(cx).turning()
                && !settings.read(cx).rising()
                && main.read(cx).view_strengths(now) == (1.0, 0.0)
                && settings.read(cx).page_strengths(now) == (1.0, 0.0)
        })
    };
    assert!(!at_rest(cx), "moving");
    // What the app does when it reads the setting again (`apply_system_reduce_motion`).
    cx.update(|_, cx| cx.set_reduce_motion(true));
    draw(cx);
    assert!(at_rest(cx), "everything at its end at once");
    assert_eq!(idle_frames(cx), 0);
    // Turned on again from Windows' settings, seconds later: GPUI's own one-shot fades
    // (the status line's) keep their start time and would only run out their rest if it
    // came back within their span.
    cx.executor().advance_clock(Duration::from_secs(1));
    draw(cx);
    cx.update(|_, cx| cx.set_reduce_motion(false));
    draw(cx);
    assert!(at_rest(cx), "nothing replays");
    assert_eq!(idle_frames(cx), 0);

    // Back to Home, turned off half-way.
    show(cx, &main, View::Home);
    draw(cx);
    cx.executor().advance_clock(Duration::from_millis(30));
    draw(cx);
    assert!(cx.update(|_, cx| main.read(cx).turning()));
    cx.update(|_, cx| cx.set_reduce_motion(true));
    draw(cx);
    assert!(!cx.update(|_, cx| main.read(cx).turning()));
    assert_eq!(idle_frames(cx), 0);
}

/// Opening Home (including pre-building Settings ahead), activating the window on Home or
/// Settings, and drilling straight into a Settings page each ask Core for its status once
/// instead of waking the hidden sibling view.
#[gpui::test]
fn opening_home_and_activating_only_asks_active_view(cx: &mut TestAppContext) {
    use snip_ipc::IpcError;
    use snip_ui::client::CoreLink;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingLink {
        status_calls: Arc<AtomicUsize>,
    }

    impl CoreLink for CountingLink {
        fn send(&self, request: Request) -> Result<Reply, IpcError> {
            if matches!(request, Request::Status) {
                self.status_calls.fetch_add(1, Ordering::SeqCst);
                return Ok(Reply::Status {
                    audio: None,
                    paused: false,
                    recording: false,
                    hook_alive: true,
                    version: "test".into(),
                    always: Always::Off,
                    failed_shortcuts: vec![],
                    first_run_done: true,
                });
            }
            Ok(Reply::Ok)
        }

        fn start_if_needed(&self) -> bool {
            true
        }
    }

    let calls = Arc::new(AtomicUsize::new(0));
    let (dir, path) = common::scratch("main", "ipc-count", Some("# test settings\n"));
    let link: Arc<dyn CoreLink> = Arc::new(CountingLink {
        status_calls: Arc::clone(&calls),
    });
    let first = store(&path);
    let (main, cx_v) = cx.add_window_view(|window, cx| {
        let load = path.clone();
        MainWindow::new(link, first, move || store(&load), Open::Home, window, cx)
    });
    cx_v.simulate_resize(View::Home.design_size());
    draw(cx_v);
    // Let `settings_ahead` create the hidden Settings view after the first frame.
    for _ in 0..2 {
        let _ = cx_v.update(|window, cx| window.simulate_next_frame(cx));
        cx_v.run_until_parked();
    }
    assert!(
        cx_v.update(|_, cx| main.read(cx).settings_view().is_some()),
        "settings_ahead built Settings"
    );
    let open_home = calls.swap(0, Ordering::SeqCst);

    // Alt-Tab away and back while Home is shown.
    cx_v.deactivate_window();
    cx_v.update(|window, _| window.activate_window());
    cx_v.run_until_parked();
    let activate_home = calls.swap(0, Ordering::SeqCst);

    // Switch to Settings (entering asks once), then Alt-Tab away and back while Settings shows.
    show(cx_v, &main, View::Settings);
    settle(cx_v);
    let enter_settings = calls.swap(0, Ordering::SeqCst);

    cx_v.deactivate_window();
    cx_v.update(|window, _| window.activate_window());
    cx_v.run_until_parked();
    let activate_settings = calls.swap(0, Ordering::SeqCst);

    // Also check `go(Open::Settings(Some(page)))` from Home before Settings is built.
    cx_v.update(|window, _| window.remove_window());
    cx_v.run_until_parked();
    let link2: Arc<dyn CoreLink> = Arc::new(CountingLink {
        status_calls: Arc::clone(&calls),
    });
    let first2 = store(&path);
    let (main2, cx2) = cx.add_window_view(|window, cx| {
        let load = path.clone();
        MainWindow::new(link2, first2, move || store(&load), Open::Home, window, cx)
    });
    draw(cx2);
    calls.store(0, Ordering::SeqCst);
    cx2.update(|window, cx| {
        main2.update(cx, |m, cx| {
            m.go(Open::Settings(Some(Page::Shortcuts)), window, cx)
        });
    });
    settle(cx2);
    let go_settings_page = calls.swap(0, Ordering::SeqCst);

    let _ = std::fs::remove_dir_all(&dir);
    eprintln!(
        "status_calls: open_home={open_home} activate_home={activate_home} \
         enter_settings={enter_settings} activate_settings={activate_settings} \
         go_settings_page={go_settings_page}"
    );
    assert_eq!(open_home, 1, "open_home should ask Core once");
    assert_eq!(activate_home, 1, "activate_home should ask Core once");
    assert_eq!(enter_settings, 1, "enter_settings should ask Core once");
    assert_eq!(
        activate_settings, 1,
        "activate_settings should ask Core once"
    );
    assert_eq!(go_settings_page, 1, "go_settings_page should ask Core once");
}

/// Settings turned to while Facet is still starting waits for it, instead of saying that it
/// isn't running.
#[gpui::test]
fn settings_waits_for_facet_that_is_still_starting(cx: &mut TestAppContext) {
    use snip_ipc::IpcError;
    use snip_ui::client::CoreLink;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// Answers once it was waited for after it was `ready`.
    #[derive(Default)]
    struct Starting {
        ready: AtomicBool,
        answers: AtomicBool,
    }

    impl CoreLink for Starting {
        fn send(&self, request: Request) -> Result<Reply, IpcError> {
            if !self.answers.load(Ordering::SeqCst) {
                return Err(IpcError::NoServer);
            }
            Ok(match request {
                Request::Status => Reply::Status {
                    audio: None,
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
        }

        fn start_if_needed(&self) -> bool {
            let ready = self.ready.load(Ordering::SeqCst);
            self.answers.store(ready, Ordering::SeqCst);
            ready
        }
    }

    let (dir, path) = common::scratch("main", "still-starting", Some("# test settings\n"));
    let core = Arc::new(Starting::default());
    let link: Arc<dyn CoreLink> = Arc::clone(&core) as _;
    let first = store(&path);
    let (main, cx) = cx.add_window_view(|window, cx| {
        let load = path.clone();
        MainWindow::new(link, first, move || store(&load), Open::Home, window, cx)
    });
    cx.simulate_resize(View::Home.design_size());
    draw(cx);
    // Settings is built ahead, behind Home, after the first frame.
    for _ in 0..2 {
        let _ = cx.update(|window, cx| window.simulate_next_frame(cx));
        cx.run_until_parked();
    }
    assert!(cx.update(|_, cx| main.read(cx).settings_view().is_some()));
    core.ready.store(true, Ordering::SeqCst);
    show(cx, &main, View::Settings);
    settle(cx);
    draw(cx);
    assert!(
        cx.debug_bounds("setting-general.summary.down").is_none(),
        "says that Facet isn't running"
    );
    assert!(cx.debug_bounds("setting-general.summary.running").is_some());
    let _ = std::fs::remove_dir_all(&dir);
}
