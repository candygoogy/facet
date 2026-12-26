//! Frame times of the main window for scripted interactions, headless (perf analysis
//! 2026-12-10, U3 and U6). Ignored by default; run it in a release build:
//!
//! `cargo nextest run -p snip-ui --release --test all --run-ignored only --no-capture frames::`
//!
//! GPUI's test platform with Windows' own text system (DirectWrite shapes every line, as in
//! the program), the executor's clock stepped one 240 Hz refresh per frame. A frame is drawn
//! when something asked for one (a next-frame callback) or an input event came in that
//! refresh; its time is GPUI's layout, prepaint and paint on this thread. Presenting is not
//! included (the test platform has no GPU). Times taken by an agent on a shared PC are
//! provisional.

// A measurement program: unwrapping is how it reports failure.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui::{
    AnyView, AppContext as _, Context, Entity, IntoElement, Modifiers, ParentElement as _,
    PlatformTextSystem, Render, ScrollDelta, ScrollEvent, Styled as _, TestAppContext,
    TestDispatcher, VisualTestContext, Window, div, point, px,
};
use snip_ipc::{Always, IpcError, Reply, Request, Server};
use snip_ui::client::{CoreClient, CoreLink, SettingsStore, Tell};
use snip_ui::main_window::{MainWindow, View};
use snip_ui::{Open, Page, home};

/// One refresh of the user's 240 Hz screen.
const FRAME: Duration = Duration::from_nanos(4_166_667);

/// How many times each scenario runs in one process; the figures are over all of them.
const REPEATS: usize = 3;

fn random_name() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!(
        r"\\.\pipe\snip-ui-frames-{}-{nanos}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

fn fake_core() -> (Server, String) {
    let pipe = random_name();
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

struct TestLink(CoreClient);

impl CoreLink for TestLink {
    fn send(&self, request: Request) -> Result<Reply, IpcError> {
        self.0.send(request)
    }

    fn start_if_needed(&self) -> bool {
        self.0.status().is_some()
    }
}

struct Quiet;

impl Tell for Quiet {
    fn tell(&self, _: Request) {}
}

fn settings_file() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let dir = exe.parent().unwrap().join("snip-ui-frames");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("settings.toml");
    std::fs::write(&path, "# frame measurement settings\n").unwrap();
    path
}

/// The program's window root: its font around the window's view.
struct Shell(AnyView);

impl Render for Shell {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .font_family(snip_ui::theme::FONT_TEXT)
            .child(self.0.clone())
    }
}

/// Windows' text system, made once per thread and kept (its platform too).
fn text_system() -> Arc<dyn PlatformTextSystem> {
    thread_local! {
        static TEXT: Arc<dyn PlatformTextSystem> = {
            let platform = gpui_platform::current_platform(true);
            let text = platform.text_system();
            std::mem::forget(platform);
            text
        };
    }
    TEXT.with(Arc::clone)
}

/// Runs `body` in a fresh app on GPUI's test platform with Windows' text system.
fn with_app(body: impl FnOnce(&mut TestAppContext)) {
    let mut cx =
        TestAppContext::build_with_text_system(TestDispatcher::new(0), None, text_system());
    cx.disable_accessibility();
    body(&mut cx);
    cx.run_until_parked();
    cx.update(|cx| cx.quit());
    cx.run_until_parked();
}

/// The main window at `open`, at that view's size, first frame drawn.
fn open(
    cx: &mut TestAppContext,
    open: Open,
) -> (Entity<MainWindow>, &mut VisualTestContext, Server) {
    let (server, pipe) = fake_core();
    let path = settings_file();
    let link: Arc<dyn CoreLink> = Arc::new(TestLink(CoreClient::on_pipe(pipe)));
    let first = SettingsStore::open(Some(path.clone()), Box::new(Quiet));
    let mut main = None;
    let (_, cx) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            MainWindow::new(
                link,
                first,
                move || SettingsStore::open(Some(path.clone()), Box::new(Quiet)),
                open,
                window,
                cx,
            )
        });
        main = Some(view.clone());
        Shell(view.into())
    });
    let view = main.unwrap();
    cx.update(|_, cx| cx.set_reduce_motion(false));
    cx.simulate_resize(View::of(open).design_size());
    cx.run_until_parked();
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
    (view, cx, server)
}

/// The real font at the minimum, design and large sizes. A 200 DIP field moves
/// below the wording on a narrow card, then back to the right as room returns.
#[test]
fn narrow_settings_keep_room_for_instructions() {
    use snip_ui::settings::{page_selector, setting_selector};
    use snip_ui::theme::{Theme, apply};

    // The Windows platform kept by text_system cannot share a process with the
    // OCR tests. Plain cargo test, unlike nextest, runs them in the same binary.
    const CHILD: &str = "SNIP_TEST_DIRECTWRITE_LAYOUT";
    if std::env::var_os(CHILD).is_none() {
        let run = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "frames::narrow_settings_keep_room_for_instructions",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            run.status.success() && String::from_utf8_lossy(&run.stdout).contains("1 passed"),
            "{run:?}"
        );
        return;
    }

    with_app(|cx| {
        let (main, cx, _core) = open(cx, Open::Settings(None));
        cx.update(|_, cx| cx.set_reduce_motion(true));
        let mut contrast = Theme::standard(true, [255, 255, 0]);
        contrast.high_contrast = Some(snip_win::HighContrastColors {
            window: [0; 3],
            window_text: [255; 3],
            highlight: contrast.accent,
            highlight_text: [0; 3],
            gray_text: [160; 3],
            hotlight: [0, 255, 255],
            btn_face: [0; 3],
            btn_text: [255; 3],
            face_3d: [0; 3],
        });
        let mut misplaced = Vec::new();
        let bounds = |cx: &mut VisualTestContext, key: String| {
            cx.debug_bounds(Box::leak(key.into_boxed_str())).unwrap()
        };
        for theme in [
            Theme::standard(false, [0, 95, 184]),
            Theme::standard(true, [255, 175, 70]),
            contrast,
        ] {
            cx.update(|_, cx| apply(theme, cx));
            for width in [1000., 660., 1440.] {
                cx.simulate_resize(gpui::size(px(width), px(506.)));
                for page in [
                    Page::General,
                    Page::Shortcuts,
                    Page::Screenshots,
                    Page::Recording,
                    Page::Text,
                    Page::About,
                ] {
                    cx.update(|window, cx| {
                        main.update(cx, |m, cx| m.go(Open::Settings(Some(page)), window, cx))
                    });
                    crate::common::draw(cx);
                    let title = bounds(cx, page_selector(page));
                    assert!(title.right() <= px(width));
                    let key = match page {
                        Page::General => "screenshots.notification",
                        Page::Screenshots => "screenshots.selection_magnifier",
                        Page::Recording => "recording.fps",
                        _ => continue,
                    };
                    let field = bounds(cx, setting_selector(key));
                    if (field.left() < px(340.)) != (width == 660.) {
                        misplaced.push((page, width, field));
                    }
                }
            }
        }
        assert!(misplaced.is_empty(), "{misplaced:?}");
    });
}

/// A frame's time, and whether an animation asked for it (a frame drawn only because input
/// came in may have had nothing to redraw in the program).
type Frame = (Duration, bool);

/// One refresh: the clock moves on, then a frame is drawn if one was asked for (or `input`
/// came in), its time pushed to `out`.
fn tick(cx: &mut VisualTestContext, input: bool, out: &mut Vec<Frame>) {
    cx.executor().advance_clock(FRAME);
    cx.run_until_parked();
    let took = cx.update(|window, cx| {
        let asked = window.simulate_next_frame(cx);
        if asked == 0 && !input {
            return None;
        }
        let start = Instant::now();
        window.draw(cx).clear(cx);
        Some((start.elapsed(), asked > 0))
    });
    out.extend(took);
}

/// Refreshes until nothing has asked for a frame for a while.
fn settle(cx: &mut VisualTestContext, out: &mut Vec<Frame>) {
    for _ in 0..120 {
        tick(cx, false, out);
    }
}

/// The pointer from `from` to `to` (DIPs), one move every second refresh (the user's 125 Hz
/// mouse), `steps` moves.
fn sweep(
    cx: &mut VisualTestContext,
    from: (f32, f32),
    to: (f32, f32),
    steps: usize,
    out: &mut Vec<Frame>,
) {
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let at = point(
            px(from.0 + (to.0 - from.0) * t),
            px(from.1 + (to.1 - from.1) * t),
        );
        cx.simulate_mouse_move(at, None, Modifiers::default());
        tick(cx, true, out);
        tick(cx, false, out);
    }
}

/// Prints the figures of all frames, then of those an animation asked for.
fn report_frames(name: &str, frames: &[Frame]) {
    let mut all: Vec<Duration> = frames.iter().map(|f| f.0).collect();
    report(name, &mut all);
    let mut animated: Vec<Duration> = frames.iter().filter(|f| f.1).map(|f| f.0).collect();
    report(&format!("{name}_animated"), &mut animated);
}

fn report(name: &str, frames: &mut [Duration]) {
    frames.sort_unstable();
    let n = frames.len();
    if n == 0 {
        println!("frames {name}: none");
        return;
    }
    let at = |q: f64| frames[((n as f64 - 1.0) * q).round() as usize].as_secs_f64() * 1e6;
    let over = frames.iter().filter(|f| **f > FRAME).count();
    println!(
        "frames {name}: n={n} p50_us={:.0} p95_us={:.0} max_us={:.0} over_4.17ms={over}",
        at(0.5),
        at(0.95),
        at(1.0)
    );
}

fn show(cx: &mut VisualTestContext, main: &Entity<MainWindow>, view: View) {
    cx.update(|window, cx| main.update(cx, |m, cx| m.show(view, window, cx)));
}

#[test]
#[ignore = "a measurement: run it in a release build, see the file's head"]
fn frame_times() {
    let mut hover = Vec::new();
    let mut scroll = Vec::new();
    let mut turn = Vec::new();
    let mut home = Vec::new();
    for _ in 0..REPEATS {
        with_app(|cx| {
            // Down the Screenshots page's rows over their labels, then up over their controls.
            let (_main, cx, _core) = open(cx, Open::Settings(Some(Page::Screenshots)));
            settle(cx, &mut Vec::new());
            sweep(cx, (600.0, 60.0), (600.0, 690.0), 125, &mut hover);
            sweep(cx, (930.0, 690.0), (930.0, 60.0), 125, &mut hover);
            settle(cx, &mut hover);
        });
        with_app(|cx| {
            // Ten wheel notches down the Shortcuts page, one every 60 ms, then ten back up.
            let (_main, cx, _core) = open(cx, Open::Settings(Some(Page::Shortcuts)));
            settle(cx, &mut Vec::new());
            let at = point(px(600.0), px(400.0));
            cx.simulate_mouse_move(at, None, Modifiers::default());
            settle(cx, &mut Vec::new());
            for dir in [-3.0_f32, 3.0] {
                for _ in 0..10 {
                    cx.simulate_event(ScrollEvent {
                        position: at,
                        delta: ScrollDelta::Lines(point(0.0, dir)),
                        ..Default::default()
                    });
                    for i in 0..14 {
                        tick(cx, i == 0, &mut scroll);
                    }
                }
                settle(cx, &mut scroll);
            }
        });
        with_app(|cx| {
            // Home to Settings and back, five times (the first turn of each window too).
            let (main, cx, _core) = open(cx, Open::Home);
            settle(cx, &mut Vec::new());
            for _ in 0..5 {
                show(cx, &main, View::Settings);
                settle(cx, &mut turn);
                show(cx, &main, View::Home);
                settle(cx, &mut turn);
            }
        });
        with_app(|cx| {
            // Across Home's title bar and controls, then over its scene, back and forth.
            let (_main, cx, _core) = open(cx, Open::Home);
            settle(cx, &mut Vec::new());
            for (ix, y) in [16.0, 50.0, 70.0, 90.0, 250.0].into_iter().enumerate() {
                let (from, to) = if ix % 2 == 0 {
                    (20.0, 640.0)
                } else {
                    (640.0, 20.0)
                };
                sweep(cx, (from, y), (to, y), 80, &mut home);
            }
            settle(cx, &mut home);
        });
    }
    report_frames("settings_hover", &hover);
    report_frames("settings_scroll", &scroll);
    report_frames("turn", &turn);
    report_frames("home_hover", &home);
}

/// U6: the first turn to Settings in a window (Settings made then, unless made ahead), from
/// the gear's `show` to the end of the turn's first frame, against the second turn's.
#[test]
#[ignore = "a measurement: run it in a release build, see the file's head"]
fn first_turn() {
    let mut first = Vec::new();
    let mut second = Vec::new();
    for _ in 0..15 {
        with_app(|cx| {
            let (main, cx, _core) = open(cx, Open::Home);
            // Home sits shown for a moment first, as before any click.
            settle(cx, &mut Vec::new());
            for out in [&mut first, &mut second] {
                cx.run_until_parked();
                let start = Instant::now();
                cx.update(|window, cx| {
                    main.update(cx, |m, cx| m.show(View::Settings, window, cx));
                    window.simulate_next_frame(cx);
                    window.draw(cx).clear(cx);
                });
                out.push(start.elapsed());
                settle(cx, &mut Vec::new());
                show(cx, &main, View::Home);
                settle(cx, &mut Vec::new());
            }
        });
    }
    report("first_turn_first_frame", &mut first);
    report("second_turn_first_frame", &mut second);
}

/// Opening the main window at each view, headless: from making its view to the end of its
/// first frame (layout, prepaint and paint on this thread; GPUI's window, the GPU and the
/// present are not included). The first open in each app pays for its text caches; the
/// figures are over all opens.
#[test]
#[ignore = "a measurement: run it in a release build, see the file's head"]
fn open_times() {
    let opens = [
        ("home", Open::Home),
        ("general", Open::Settings(Some(Page::General))),
        ("shortcuts", Open::Settings(Some(Page::Shortcuts))),
        ("screenshots", Open::Settings(Some(Page::Screenshots))),
        ("recording", Open::Settings(Some(Page::Recording))),
        ("text", Open::Settings(Some(Page::Text))),
        ("about", Open::Settings(Some(Page::About))),
    ];
    let mut times: Vec<Vec<Duration>> = vec![Vec::new(); opens.len()];
    for _ in 0..9 {
        for (ix, (_, at)) in opens.iter().enumerate() {
            with_app(|cx| {
                let start = Instant::now();
                let (_main, _cx, _core) = open(cx, *at);
                times[ix].push(start.elapsed());
            });
        }
    }
    for ((name, _), mut t) in opens.iter().zip(times) {
        report(&format!("open_{name}"), &mut t);
    }
}

/// Refreshes `n` times with nothing happening: how many frames were asked for.
fn idle_frames(cx: &mut VisualTestContext, n: usize) -> usize {
    let mut out = Vec::new();
    for _ in 0..n {
        tick(cx, false, &mut out);
    }
    out.len()
}

/// Settings turning from page to page (every page, there and back), Home's delay menu
/// opening and closing, and first run's entrance: each frame's time, and how many frames are
/// asked for during a second at rest after each has settled (none expected).
#[test]
#[ignore = "a measurement: run it in a release build, see the file's head"]
fn page_menu_and_first_run_frames() {
    let pages = [
        Page::General,
        Page::Shortcuts,
        Page::Screenshots,
        Page::Recording,
        Page::Text,
        Page::About,
    ];
    let (mut turns, mut menu, mut first_run) = (Vec::new(), Vec::new(), Vec::new());
    let mut at_rest = Vec::new();
    for _ in 0..REPEATS {
        with_app(|cx| {
            let (main, cx, _core) = open(cx, Open::Settings(Some(Page::General)));
            settle(cx, &mut Vec::new());
            at_rest.push(("settings", idle_frames(cx, 240)));
            let settings = cx.update(|_, cx| main.read(cx).settings_view().unwrap());
            for page in pages.iter().skip(1).chain(pages.iter().rev().skip(1)) {
                cx.update(|_, cx| settings.update(cx, |s, cx| s.show_page(*page, cx)));
                tick(cx, true, &mut turns);
                settle(cx, &mut turns);
            }
            at_rest.push(("settings_after_turns", idle_frames(cx, 240)));
        });
        with_app(|cx| {
            cx.update(snip_ui::init_keyboard);
            let (main, cx, _core) = open(cx, Open::Home);
            settle(cx, &mut Vec::new());
            at_rest.push(("home", idle_frames(cx, 240)));
            for _ in 0..3 {
                // The delay list's field, at the command bar's right end beside the gear:
                // by place, as GPUI records no selectors in a release build.
                let bar = home::HOME_HEIGHT - home::STAGE_H - 1.0 - home::BAR_H / 2.0;
                cx.simulate_click(point(px(560.0), px(bar)), Modifiers::default());
                let before = menu.iter().filter(|f: &&Frame| f.1).count();
                tick(cx, true, &mut menu);
                settle(cx, &mut menu);
                assert!(
                    menu.iter().filter(|f| f.1).count() > before,
                    "the list opens over several frames"
                );
                at_rest.push(("menu_open", idle_frames(cx, 240)));
                cx.simulate_keystrokes("escape");
                tick(cx, true, &mut menu);
                settle(cx, &mut menu);
            }
            let home = cx.update(|_, cx| main.read(cx).view() == View::Home);
            assert!(home, "the clicks met the list, not the gear");
            at_rest.push(("home_after_menus", idle_frames(cx, 240)));
        });
        with_app(|cx| {
            let path = settings_file();
            let store = SettingsStore::open(Some(path), Box::new(Quiet));
            let (_, cx) = cx.add_window_view(|window, cx| {
                snip_ui::first_run::FirstRunPage::new(store, window, cx)
            });
            cx.update(|_, cx| cx.set_reduce_motion(false));
            cx.simulate_resize(gpui::size(px(520.0), px(1000.0)));
            cx.run_until_parked();
            let start = Instant::now();
            cx.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            });
            first_run.push((start.elapsed(), false));
            settle(cx, &mut first_run);
            at_rest.push(("first_run", idle_frames(cx, 240)));
        });
    }
    report_frames("settings_page_turns", &turns);
    report_frames("home_menu", &menu);
    report_frames("first_run_entrance", &first_run);
    for (name, n) in at_rest {
        println!("at_rest {name}: {n} frames asked in 240 refreshes");
    }
}
