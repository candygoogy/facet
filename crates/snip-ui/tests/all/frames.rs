//! Headless frame times for scripted interactions with the main window.
//!
//! GPUI's test platform with Windows' own text system (DirectWrite shapes every line, as in
//! the program), the executor's clock stepped one 240 Hz refresh per frame. A frame is drawn
//! when something asked for one (a next-frame callback) or an input event came in that
//! refresh; its time is GPUI's layout, prepaint and paint on this thread. Presenting is not
//! included (the test platform has no GPU). Times taken by an agent on a shared PC are
//! provisional.

// A measurement program: unwrapping is how it reports failure.

use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    AnyView, AppContext as _, Context, Entity, IntoElement, ParentElement as _, PlatformTextSystem,
    Render, Styled as _, TestAppContext, TestDispatcher, VisualTestContext, Window, div, px,
};
use snip_ui::client::SettingsStore;
use snip_ui::main_window::{MainWindow, View};
use snip_ui::{Open, Page};

use crate::common::{FakeCore, Quiet};

fn settings_file() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let dir = exe.parent().unwrap().join("snip-ui-frames");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("settings.toml");
    std::fs::write(
        &path,
        "# frame measurement settings\n[general]\nonline = \"off\"\n",
    )
    .unwrap();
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
) -> (Entity<MainWindow>, &mut VisualTestContext, FakeCore) {
    let core = FakeCore::start();
    let path = settings_file();
    let link = core.link();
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
    (view, cx, core)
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
                    if page == Page::Text {
                        // The long pen description wraps at minimum width. Its
                        // switch and its neighbour move apart to fit the extra line.
                        let pen = bounds(cx, setting_selector("text.pen_hides_words"));
                        let auto = bounds(cx, setting_selector("text.extractor_auto_copy"));
                        let join =
                            bounds(cx, setting_selector("text.extractor_remove_line_breaks"));
                        let gap = auto.center().y - pen.center().y;
                        let normal = join.center().y - auto.center().y;
                        assert!(gap > px(0.) && normal > px(0.));
                        assert_eq!(
                            gap > normal + px(1.),
                            width == 660.,
                            "{width}: {gap:?}, {normal:?}"
                        );
                        assert_eq!(pen.right(), auto.right());
                        assert_eq!(auto.right(), join.right());
                    }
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
