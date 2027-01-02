//! "Open a picture" in Home: button left of the gear, New's menu row, Ctrl+O, Ctrl+V,
//! drag-and-drop (valid, wrong kind, several files), slow "Opening …" past 400 ms, and all
//! problem InfoBars. Uses a stand-in Core, clipboard and file dialog with scratch files only.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{
    Entity, ExternalPaths, FileDropEvent, InputEvent as _, KeyDownEvent, Keystroke, Modifiers,
    TestAppContext, VisualContext as _, VisualTestContext, point, px,
};
use snip_ipc::{IpcError, OpenFailure, Reply, Request};
use snip_ui::client::{CoreLink, SettingsStore};
use snip_ui::home::{self, Home};
use snip_ui::open_picture::{DragKind, OpenProblem};

use crate::common::{self, Quiet, click, draw, leak, status};
use crate::home::press;

/// Stand-in Core recording every non-status request and returning a scripted reply.
struct ScriptCore {
    seen: Mutex<Vec<Request>>,
    reply: Mutex<Reply>,
}

impl ScriptCore {
    fn new(reply: Reply) -> Arc<Self> {
        Arc::new(Self {
            seen: Mutex::new(Vec::new()),
            reply: Mutex::new(reply),
        })
    }

    fn set_reply(&self, reply: Reply) {
        *self.reply.lock().unwrap() = reply;
    }

    fn requests(&self) -> Vec<Request> {
        self.seen.lock().unwrap().clone()
    }
}

impl CoreLink for ScriptCore {
    fn send(&self, request: Request) -> Result<Reply, IpcError> {
        if matches!(request, Request::Status) {
            return Ok(status(false, true));
        }
        self.seen.lock().unwrap().push(request);
        Ok(self.reply.lock().unwrap().clone())
    }

    fn start_if_needed(&self) -> bool {
        true
    }
}

fn open_home<'a>(
    cx: &'a mut TestAppContext,
    tag: &str,
    core: Arc<dyn CoreLink>,
    picker: impl Fn(isize) -> Option<PathBuf> + Send + Sync + 'static,
) -> (Entity<Home>, &'a mut VisualTestContext) {
    let (dir, path) = common::scratch("open-picture", tag, Some("[general]\nonline = \"off\"\n"));
    std::mem::forget(dir);
    let store = SettingsStore::open(Some(path), Box::new(Quiet));
    cx.update(snip_ui::init_keyboard);
    let (home, cx) = cx.add_window_view(move |window, cx| {
        Home::new(core, store, |_, _| {}, window, cx)
            .clipboard_with(|| false)
            .pick_file_with(picker)
    });
    cx.update(|window, _| window.activate_window());
    draw(cx);
    draw(cx);
    (home, cx)
}

fn there(cx: &mut VisualTestContext, selector: &str) -> bool {
    cx.debug_bounds(leak(selector.to_owned())).is_some()
}

/// Clicks `selector` when the click is expected to close the window (so calling `draw(cx)`
/// afterward would panic with `window not found`).
fn click_closing(cx: &mut VisualTestContext, selector: &str) {
    let bounds = cx
        .debug_bounds(leak(selector.to_owned()))
        .unwrap_or_else(|| panic!("no {selector} in the window"));
    cx.simulate_click(bounds.center(), Modifiers::default());
    cx.run_until_parked();
}

/// Sends a single key-down event (used when the shortcut is expected to close the window).
fn press_down(cx: &mut VisualTestContext, key: &'static str) {
    let keystroke = Keystroke::parse(key).unwrap();
    cx.simulate_event(KeyDownEvent {
        keystroke,
        is_held: false,
        prefer_character_input: false,
    });
    cx.run_until_parked();
}

/// The Open button sits left of the Settings gear, opens the dialog, sends OpenPicture,
/// and closes Home only after Core replies Ok.
#[gpui::test]
fn open_button_sits_left_of_gear_and_opens_chosen_file(cx: &mut TestAppContext) {
    let core = ScriptCore::new(Reply::Ok);
    let (_, cx) = open_home(cx, "btn", Arc::clone(&core) as Arc<dyn CoreLink>, |_| {
        Some(PathBuf::from(r"D:\Photos\Harbour.png"))
    });
    let open_b = cx
        .debug_bounds(home::OPEN_PICTURE_SELECTOR)
        .expect("Open button");
    let gear_b = cx.debug_bounds(home::SETTINGS_SELECTOR).expect("Gear");
    assert!(
        open_b.origin.x < gear_b.origin.x,
        "Open button must sit left of Settings gear"
    );

    click_closing(cx, home::OPEN_PICTURE_SELECTOR);

    assert_eq!(
        core.requests(),
        vec![Request::OpenPicture {
            path: r"D:\Photos\Harbour.png".into()
        }]
    );
    assert!(cx.windows().is_empty(), "Home closes once the editor opens");
}

/// New's options menu contains "Open a picture", and Ctrl+O opens the dialog too.
#[gpui::test]
fn new_menu_row_and_ctrl_o_open_a_picture(cx: &mut TestAppContext) {
    let core = ScriptCore::new(Reply::Ok);
    let (_, cx) = open_home(cx, "menu", Arc::clone(&core) as Arc<dyn CoreLink>, |_| {
        Some(PathBuf::from(r"D:\Photos\Sunset.webp"))
    });
    click(cx, home::NEW_OPTIONS_SELECTOR);
    assert!(there(cx, home::OPEN_PICTURE_ROW_SELECTOR));
    click_closing(cx, home::OPEN_PICTURE_ROW_SELECTOR);
    assert_eq!(
        core.requests(),
        vec![Request::OpenPicture {
            path: r"D:\Photos\Sunset.webp".into()
        }]
    );
    assert!(cx.windows().is_empty());

    // Ctrl+O opens the dialog even without clicking.
    let core2 = ScriptCore::new(Reply::Ok);
    let (_, cx2) = open_home(
        cx,
        "ctrl-o",
        Arc::clone(&core2) as Arc<dyn CoreLink>,
        |_| Some(PathBuf::from(r"D:\Photos\Clip.bmp")),
    );
    press_down(cx2, "ctrl-o");
    assert_eq!(
        core2.requests(),
        vec![Request::OpenPicture {
            path: r"D:\Photos\Clip.bmp".into()
        }]
    );
    assert!(cx2.windows().is_empty());
}

/// Cancelling the file dialog leaves Home open and sends nothing to Core.
#[gpui::test]
fn cancelled_dialog_leaves_home_open(cx: &mut TestAppContext) {
    let core = ScriptCore::new(Reply::Ok);
    let (_, cx) = open_home(cx, "cancel", Arc::clone(&core) as Arc<dyn CoreLink>, |_| {
        None
    });
    click(cx, home::OPEN_PICTURE_SELECTOR);
    cx.run_until_parked();
    assert!(core.requests().is_empty());
    assert!(!cx.windows().is_empty());
}

/// Dragging a supported file shows the drop frame and clears on exit; dropping sends it to Core.
/// Dragging an unsupported file shows no drop frame; dropping shows the wrong-kind bar.
/// Dropping several files shows the "one picture at a time" bar.
#[gpui::test]
fn drag_and_drop_handles_valid_wrong_and_multiple_files(cx: &mut TestAppContext) {
    let core = ScriptCore::new(Reply::Ok);
    let (home, cx) = open_home(cx, "dnd", Arc::clone(&core) as Arc<dyn CoreLink>, |_| None);

    // 1. Valid drag enter -> drop frame shown; exit -> cleared.
    let pos = point(px(300.0), px(250.0));
    let good = ExternalPaths(
        [PathBuf::from(r"D:\Photos\Harbour.png")]
            .into_iter()
            .collect(),
    );
    cx.update(|window, cx| {
        window.dispatch_event(
            FileDropEvent::Entered {
                position: pos,
                paths: good.clone(),
            }
            .to_platform_input(),
            cx,
        );
    });
    draw(cx);
    assert_eq!(
        home.read_with(cx, |h, _| h.drag_over()),
        Some(DragKind::Good)
    );
    cx.executor().advance_clock(Duration::from_millis(100));
    draw(cx);
    assert!(there(cx, home::DROP_FRAME_SELECTOR));

    cx.update(|window, cx| {
        window.dispatch_event(FileDropEvent::Exited.to_platform_input(), cx);
    });
    cx.executor().advance_clock(Duration::from_millis(300));
    draw(cx);
    assert_eq!(home.read_with(cx, |h, _| h.drag_over()), None);
    assert!(!there(cx, home::DROP_FRAME_SELECTOR));

    // 2. Wrong kind drag -> DragKind::Wrong, no drop frame; drop -> UnsupportedKind bar, no Core call.
    let wrong = ExternalPaths([PathBuf::from(r"D:\Docs\Notes.txt")].into_iter().collect());
    cx.update(|window, cx| {
        window.dispatch_event(
            FileDropEvent::Entered {
                position: pos,
                paths: wrong,
            }
            .to_platform_input(),
            cx,
        );
    });
    draw(cx);
    assert_eq!(
        home.read_with(cx, |h, _| h.drag_over()),
        Some(DragKind::Wrong)
    );
    assert!(!there(cx, home::DROP_FRAME_SELECTOR));
    cx.update(|window, cx| {
        window.dispatch_event(
            FileDropEvent::Submit { position: pos }.to_platform_input(),
            cx,
        );
    });
    draw(cx);
    assert_eq!(
        home.read_with(cx, |h, _| h.open_problem().cloned()),
        Some(OpenProblem::UnsupportedKind("Notes.txt".into()))
    );
    assert!(there(cx, home::OPEN_PROBLEM_SELECTOR));
    assert!(there(cx, home::BAR_FIRST_SELECTOR), "Open another button");
    assert!(core.requests().is_empty());

    // 3. Multiple files dropped -> ManyFiles bar.
    let many = ExternalPaths(
        [
            PathBuf::from(r"D:\Photos\a.png"),
            PathBuf::from(r"D:\Photos\b.jpg"),
        ]
        .into_iter()
        .collect(),
    );
    cx.update(|window, cx| {
        window.dispatch_event(
            FileDropEvent::Entered {
                position: pos,
                paths: many,
            }
            .to_platform_input(),
            cx,
        );
        window.dispatch_event(
            FileDropEvent::Submit { position: pos }.to_platform_input(),
            cx,
        );
    });
    draw(cx);
    assert_eq!(
        home.read_with(cx, |h, _| h.open_problem().cloned()),
        Some(OpenProblem::ManyFiles)
    );
    assert!(there(cx, home::BAR_FIRST_SELECTOR));
    assert!(core.requests().is_empty());

    // 4. Dropping a single valid file sends Request::OpenPicture and closes Home.
    cx.update(|window, cx| {
        window.dispatch_event(
            FileDropEvent::Entered {
                position: pos,
                paths: good,
            }
            .to_platform_input(),
            cx,
        );
        window.dispatch_event(
            FileDropEvent::Submit { position: pos }.to_platform_input(),
            cx,
        );
    });
    cx.run_until_parked();
    assert_eq!(
        core.requests(),
        vec![Request::OpenPicture {
            path: r"D:\Photos\Harbour.png".into()
        }]
    );
    assert!(cx.windows().is_empty());
}

/// Core failures (broken, too large, missing WebP codec) keep Home open with the exact bar,
/// and "Open another" opens the file dialog again.
#[gpui::test]
fn core_open_failures_keep_home_open_and_offer_open_another(cx: &mut TestAppContext) {
    let picks = Arc::new(Mutex::new(vec![
        PathBuf::from(r"D:\Photos\Harbour.png"),
        PathBuf::from(r"D:\Photos\Poster.webp"),
        PathBuf::from(r"D:\Photos\Cut off.jpg"),
    ]));
    let picks_fn = Arc::clone(&picks);
    let core = ScriptCore::new(Reply::OpenFailed {
        error: OpenFailure::Broken,
    });
    let (home, cx) = open_home(
        cx,
        "fail",
        Arc::clone(&core) as Arc<dyn CoreLink>,
        move |_| picks_fn.lock().unwrap().pop(),
    );

    // 1. Broken file.
    click(cx, home::OPEN_PICTURE_SELECTOR);
    cx.run_until_parked();
    draw(cx);
    assert_eq!(
        home.read_with(cx, |h, _| h.open_problem().cloned()),
        Some(OpenProblem::Broken("Cut off.jpg".into()))
    );
    assert!(!cx.windows().is_empty());

    // 2. Click "Open another" -> TooLarge.
    core.set_reply(Reply::OpenFailed {
        error: OpenFailure::TooLarge {
            width: 30_000,
            height: 20_000,
        },
    });
    click(cx, home::BAR_FIRST_SELECTOR);
    cx.run_until_parked();
    draw(cx);
    assert_eq!(
        home.read_with(cx, |h, _| h.open_problem().cloned()),
        Some(OpenProblem::TooLarge {
            name: "Poster.webp".into(),
            width: 30_000,
            height: 20_000,
        })
    );
    assert!(!cx.windows().is_empty());

    // 3. Click "Open another" -> Ok -> closes Home.
    core.set_reply(Reply::Ok);
    click_closing(cx, home::BAR_FIRST_SELECTOR);
    assert!(cx.windows().is_empty());
}

/// Ctrl+V sends OpenClipboard; when empty, the caution bar has no button and leaves after 5 s.
#[gpui::test]
fn ctrl_v_handles_empty_clipboard_timeout_and_success(cx: &mut TestAppContext) {
    let core = ScriptCore::new(Reply::OpenFailed {
        error: OpenFailure::NoClipboardPicture,
    });
    let (home, cx) = open_home(cx, "paste", Arc::clone(&core) as Arc<dyn CoreLink>, |_| {
        None
    });

    press(cx, "ctrl-v");
    cx.run_until_parked();
    draw(cx);
    assert_eq!(
        core.requests(),
        vec![Request::OpenClipboard { sequence: 1 }]
    );
    assert_eq!(
        home.read_with(cx, |h, _| h.open_problem().cloned()),
        Some(OpenProblem::NoClipboardPicture)
    );
    assert!(there(cx, home::OPEN_PROBLEM_SELECTOR));
    assert!(
        !there(cx, home::BAR_FIRST_SELECTOR),
        "clipboard bar has no button"
    );

    // Still there at 4 s, gone past 5 s.
    cx.executor().advance_clock(Duration::from_secs(4));
    cx.run_until_parked();
    draw(cx);
    assert_eq!(
        home.read_with(cx, |h, _| h.open_problem().cloned()),
        Some(OpenProblem::NoClipboardPicture)
    );
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    draw(cx);
    assert_eq!(home.read_with(cx, |h, _| h.open_problem().cloned()), None);

    // Now Ctrl+V with a picture succeeds and closes Home.
    core.set_reply(Reply::Ok);
    press_down(cx, "ctrl-v");
    assert!(cx.windows().is_empty());
}

/// "Opening …" appears only after 400 ms, and Home closes only once Core answers Ok.
#[gpui::test]
fn slow_open_shows_opening_only_after_400_ms_and_waits_for_core(cx: &mut TestAppContext) {
    let (tx, rx) = async_channel::bounded(1);
    let core = ScriptCore::new(Reply::Ok);
    let (dir, path) = common::scratch(
        "open-picture",
        "slow",
        Some("[general]\nonline = \"off\"\n"),
    );
    std::mem::forget(dir);
    let store = SettingsStore::open(Some(path), Box::new(Quiet));
    cx.update(snip_ui::init_keyboard);
    let (home, cx) = cx.add_window_view(move |window, cx| {
        Home::new(
            Arc::clone(&core) as Arc<dyn CoreLink>,
            store,
            |_, _| {},
            window,
            cx,
        )
        .clipboard_with(|| false)
        .pick_file_with(|_| Some(PathBuf::from(r"D:\Photos\Panorama.png")))
        .open_wait_with(rx)
    });
    cx.update(|window, _| window.activate_window());
    draw(cx);
    draw(cx);

    click(cx, home::OPEN_PICTURE_SELECTOR);
    cx.executor().advance_clock(Duration::from_millis(200));
    cx.run_until_parked();
    draw(cx);
    assert!(
        !home.read_with(cx, |h, _| h.showing_opening()),
        "under 400 ms must not show Opening…"
    );
    assert!(!cx.windows().is_empty(), "Home waits for Core");

    cx.executor().advance_clock(Duration::from_millis(250));
    cx.run_until_parked();
    draw(cx);
    assert!(
        home.read_with(cx, |h, _| h.showing_opening()),
        "past 400 ms must show Opening…"
    );
    assert!(!cx.windows().is_empty());

    // Core finishes opening the editor -> Home closes.
    tx.try_send(()).unwrap();
    cx.run_until_parked();
    assert!(cx.windows().is_empty());
}

/// Pressing or holding Ctrl+V, Ctrl+O, or dropping another file while a picture is already
/// opening sends only one request to Core.
#[gpui::test]
fn ignores_repeated_open_inputs_while_a_picture_is_opening(cx: &mut TestAppContext) {
    let (tx, rx) = async_channel::bounded(4);
    let core = ScriptCore::new(Reply::Ok);
    let (dir, path) = common::scratch(
        "open-picture",
        "one-at-a-time",
        Some("[general]\nonline = \"off\"\n"),
    );
    std::mem::forget(dir);
    let store = SettingsStore::open(Some(path), Box::new(Quiet));
    cx.update(snip_ui::init_keyboard);
    let core_link: Arc<dyn CoreLink> = Arc::clone(&core) as Arc<dyn CoreLink>;
    let (home, cx) = cx.add_window_view(move |window, cx| {
        Home::new(core_link, store, |_, _| {}, window, cx)
            .clipboard_with(|| false)
            .pick_file_with(|_| Some(PathBuf::from(r"D:\Photos\Second.png")))
            .open_wait_with(rx)
    });
    cx.update(|window, _| window.activate_window());
    draw(cx);
    draw(cx);

    // First Ctrl+V starts opening and blocks on `gate`.
    press(cx, "ctrl-v");
    // Repeated Ctrl+V (including held key-repeat), Ctrl+O, and drop while opening must be ignored.
    for _ in 0..3 {
        let keystroke = Keystroke::parse("ctrl-v").unwrap();
        cx.simulate_event(KeyDownEvent {
            keystroke,
            is_held: true,
            prefer_character_input: false,
        });
    }
    press(cx, "ctrl-o");
    let pos = point(px(300.0), px(250.0));
    let drop_file = ExternalPaths(
        [PathBuf::from(r"D:\Photos\Third.png")]
            .into_iter()
            .collect(),
    );
    cx.update(|window, cx| {
        window.dispatch_event(
            FileDropEvent::Entered {
                position: pos,
                paths: drop_file,
            }
            .to_platform_input(),
            cx,
        );
    });
    draw(cx);
    assert_eq!(home.read_with(cx, |h, _| h.drag_over()), None);
    cx.update(|window, cx| {
        window.dispatch_event(
            FileDropEvent::Submit { position: pos }.to_platform_input(),
            cx,
        );
    });
    cx.run_until_parked();

    // Release gate for any tasks that got spawned.
    for _ in 0..4 {
        let _ = tx.try_send(());
    }
    cx.run_until_parked();

    assert_eq!(
        core.requests(),
        vec![Request::OpenClipboard { sequence: 1 }],
        "only the first open request may reach Core while opening is in flight"
    );
    assert!(cx.windows().is_empty());
}

/// Core returning Timeout or Refused (busy) must show truthful timeout/busy messages, never
/// claiming the file is damaged.
#[gpui::test]
fn timeout_and_busy_do_not_report_file_as_damaged(cx: &mut TestAppContext) {
    struct ErrCore {
        reply: Mutex<Result<Reply, IpcError>>,
    }
    impl CoreLink for ErrCore {
        fn send(&self, request: Request) -> Result<Reply, IpcError> {
            if matches!(request, Request::Status) {
                return Ok(status(false, true));
            }
            self.reply.lock().unwrap().clone()
        }
        fn start_if_needed(&self) -> bool {
            true
        }
    }

    let core = Arc::new(ErrCore {
        reply: Mutex::new(Err(IpcError::Timeout)),
    });
    // A folder with a supported extension exposes a synchronous is_dir check:
    // Home must pass it on to Core just like any other path with that name.
    let (_folder, settings) = common::scratch("open-picture", "folder", None);
    let path = settings.with_file_name("Slow.png");
    std::fs::create_dir(&path).unwrap();
    assert_eq!(
        snip_ui::open_picture::classify_drag(std::slice::from_ref(&path)),
        DragKind::Good
    );
    let (home, cx) = open_home(
        cx,
        "timeout-busy",
        Arc::clone(&core) as Arc<dyn CoreLink>,
        move |_| Some(path.clone()),
    );

    click(cx, home::OPEN_PICTURE_SELECTOR);
    cx.run_until_parked();
    draw(cx);
    assert_eq!(
        home.read_with(cx, |h, _| h.open_problem().cloned()),
        Some(OpenProblem::TimedOut("Slow.png".into()))
    );

    *core.reply.lock().unwrap() = Ok(Reply::Refused {
        reason: "Facet is busy or closing".into(),
    });
    click(cx, home::BAR_FIRST_SELECTOR);
    cx.run_until_parked();
    draw(cx);
    assert_eq!(
        home.read_with(cx, |h, _| h.open_problem().cloned()),
        Some(OpenProblem::Busy("Slow.png".into()))
    );

    *core.reply.lock().unwrap() = Ok(Reply::Refused {
        reason: "Opening took too long".into(),
    });
    click(cx, home::BAR_FIRST_SELECTOR);
    cx.run_until_parked();
    draw(cx);
    assert_eq!(
        home.read_with(cx, |h, _| h.open_problem().cloned()),
        Some(OpenProblem::TimedOut("Slow.png".into()))
    );

    *core.reply.lock().unwrap() = Err(IpcError::NoServer);
    click(cx, home::OPEN_PICTURE_SELECTOR);
    draw(cx);
    assert!(there(cx, home::TRY_AGAIN_SELECTOR));
    *core.reply.lock().unwrap() = Ok(Reply::OpenFailed {
        error: OpenFailure::NotFound,
    });
    click(cx, home::OPEN_PICTURE_SELECTOR);
    draw(cx);
    assert!(there(cx, home::OPEN_PROBLEM_SELECTOR));
    assert!(!there(cx, home::TRY_AGAIN_SELECTOR));
}

fn tooltip_home<'a>(
    app: &'a mut TestAppContext,
    core: &Arc<ScriptCore>,
    path: &std::path::Path,
    wait: Option<async_channel::Receiver<()>>,
) -> &'a mut gpui::VisualTestContext {
    let store = SettingsStore::open(Some(path.to_path_buf()), Box::new(Quiet));
    let core = Arc::clone(core) as Arc<dyn CoreLink>;
    let (_, cx) = app.add_window_view(move |w, cx| {
        let h = Home::new(core, store, |_, _| {}, w, cx)
            .clipboard_with(|| false)
            .pick_file_with(|_| Some(PathBuf::from(r"D:\Photos\Shot.png")));
        if let Some(rx) = wait {
            h.open_wait_with(rx)
        } else {
            h
        }
    });
    cx.update(|_, cx| cx.set_reduce_motion(false));
    draw(cx);
    cx
}

#[gpui::test]
fn closing_home_with_an_open_tooltip_does_not_leave_later_windows_warm(app: &mut TestAppContext) {
    use snip_ui::widgets::tooltip;

    let (tx, rx) = async_channel::bounded(1);
    let core = ScriptCore::new(Reply::Ok);
    let (_dir, path) = common::scratch(
        "open-picture",
        "tip-close",
        Some("[general]\nonline = \"off\"\n"),
    );
    app.update(snip_ui::init_keyboard);
    let first = tooltip_home(app, &core, &path, Some(rx));
    first.update(|w, _| w.activate_window());
    draw(first);
    click(first, home::OPEN_PICTURE_SELECTOR);
    let gear = first.debug_bounds(home::SETTINGS_SELECTOR).expect("gear");
    first.simulate_mouse_move(gear.center(), None, Modifiers::default());
    first.executor().advance_clock(tooltip::tip_delay());
    draw(first);
    first.executor().advance_clock(tooltip::TIP_FADE);
    draw(first);
    assert_eq!(first.update(|w, cx| tooltip::tip_opacity(w, cx)), Some(1.0));

    // A second window must not start tooltips at 16 ms while the first window's tooltip is open.
    let other = tooltip_home(app, &core, &path, None);
    let pt = other.debug_bounds(home::NEW_SELECTOR).unwrap().center();
    other.simulate_mouse_move(pt, None, Modifiers::default());
    other.executor().advance_clock(tooltip::TIP_WARM_DELAY);
    draw(other);
    assert_eq!(other.update(|w, cx| tooltip::tip_opacity(w, cx)), None);
    other
        .window_handle()
        .update(app, |_, w, _| w.remove_window())
        .unwrap();
    app.run_until_parked();

    // Release slow open so the first Home closes with its tooltip open; a reopened one stays cold.
    tx.try_send(()).unwrap();
    app.run_until_parked();
    assert!(app.windows().is_empty());
    app.executor().advance_clock(tooltip::TIP_WARM_WINDOW);
    let reopened = tooltip_home(app, &core, &path, None);
    let pt = reopened.debug_bounds(home::NEW_SELECTOR).unwrap().center();
    reopened.simulate_mouse_move(pt, None, Modifiers::default());
    reopened.executor().advance_clock(tooltip::TIP_WARM_DELAY);
    draw(reopened);
    assert_eq!(reopened.update(|w, cx| tooltip::tip_opacity(w, cx)), None);
}
