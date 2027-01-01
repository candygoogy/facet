//! "Allow Facet to go online" and what follows from it, in Home and in Settings > About.
//! The updater is a stand-in: nothing here starts a program, opens a browser or goes online.

// A test program: unwrapping is how it reports failure.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use gpui::{Entity, TestAppContext, VisualTestContext, px, size};
use snip_ipc::{IpcError, Reply, Request};
use snip_settings::Online;
use snip_ui::client::{CoreLink, SettingsStore};
use snip_ui::home::{self, Home};
use snip_ui::main_window::{MainWindow, View};
use snip_ui::settings::{SettingsWindow, setting_selector};
use snip_ui::updates::{self, Consent, Failed, Helper, Now, Running};
use snip_ui::{Open, Page};
use snip_update::{FailedJob, Failure, Job, Known, Snapshot, State};

use crate::common::{self, Quiet, Scratch, click, draw, leak, read, status};
use crate::home::press;

const DAY: u64 = 86_400;
const TODAY: u64 = 1_798_362_720;
const SWITCH: &str = "general.online";
const BUTTON: &str = "about.updates.button";
const MB: u64 = 1 << 20;

/// What the stand-in updater says, and what was asked of it.
#[derive(Default)]
struct Script {
    status: Option<State>,
    last: Option<State>,
    saved: Option<Snapshot>,
    checked: Option<u64>,
    now: u64,
    /// The running job's exit code, once it has one.
    exit: Option<i32>,
    started: Vec<String>,
    opened: Vec<String>,
    cancels: u32,
    kills: u32,
    /// Every question of its pipe and its files.
    reads: u32,
}

#[derive(Clone, Default)]
struct Updater(Arc<Mutex<Script>>);

impl Updater {
    fn get(&self) -> MutexGuard<'_, Script> {
        self.0.lock().unwrap()
    }

    fn started(&self) -> Vec<String> {
        self.get().started.clone()
    }

    /// The running job says `state`.
    fn says(&self, state: State) {
        self.get().status = Some(state);
    }

    /// The running job ends with `code`, leaving `last`.
    fn ends(&self, code: i32, last: Option<State>) {
        let mut s = self.get();
        s.status = None;
        s.last = last;
        s.exit = Some(code);
    }
}

impl Running for Updater {
    fn exit(&mut self) -> Option<Option<i32>> {
        self.get().exit.map(Some)
    }

    fn kill(&mut self) {
        self.get().kills += 1;
    }
}

impl Helper for Updater {
    fn start(&self, job: Job, _: Consent) -> io::Result<Box<dyn Running>> {
        let mut s = self.get();
        s.exit = None;
        s.started.push(match job {
            Job::Daily => "daily".into(),
            Job::Check => "check".into(),
            Job::Download(v) => format!("download {v}"),
            Job::Install(v) => format!("install {v}"),
        });
        Ok(Box::new(self.clone()))
    }

    fn status(&self) -> Option<State> {
        let mut s = self.get();
        s.reads += 1;
        s.status.clone()
    }

    fn cancel(&self) -> Option<State> {
        let mut s = self.get();
        s.cancels += 1;
        s.status.as_ref().map(|_| State::Cancelled)
    }

    fn last(&self) -> Option<State> {
        let mut s = self.get();
        s.reads += 1;
        s.last.clone()
    }

    fn snapshot(&self) -> Option<Snapshot> {
        let mut s = self.get();
        s.reads += 1;
        s.saved
            .clone()
            .or_else(|| s.last.clone().map(Snapshot::from))
    }

    fn last_checked(&self) -> Option<u64> {
        let mut s = self.get();
        s.reads += 1;
        s.checked
    }

    fn now(&self) -> u64 {
        self.get().now
    }

    fn open(&self, address: &str) {
        self.get().opened.push(address.to_owned());
    }
}

/// A Core that answers at once: paused, set up, recording.
#[derive(Clone, Copy)]
struct Core {
    paused: bool,
    setup_done: bool,
    recording: bool,
}

const READY: Core = Core {
    paused: false,
    setup_done: true,
    recording: false,
};

impl CoreLink for Core {
    fn send(&self, _: Request) -> Result<Reply, IpcError> {
        let mut reply = status(self.paused, self.setup_done);
        if let Reply::Status { recording, .. } = &mut reply {
            *recording = self.recording;
        }
        Ok(reply)
    }

    fn start_if_needed(&self) -> bool {
        true
    }
}

/// The stand-in and a settings file with `online` as its word (no key for `None`).
fn world(cx: &mut TestAppContext, tag: &str, online: Option<&str>) -> (Updater, Scratch, PathBuf) {
    let updater = Updater::default();
    updater.get().now = TODAY;
    let helper = Arc::new(updater.clone());
    cx.update(|cx| updates::share(helper, cx));
    let text = online.map(|word| format!("[general]\nonline = \"{word}\"\n"));
    let (dir, path) = common::scratch("updates", tag, Some(&text.unwrap_or_default()));
    (updater, dir, path)
}

fn store(path: &Path) -> SettingsStore {
    SettingsStore::open(Some(path.to_owned()), Box::new(Quiet))
}

fn open_home<'a>(
    cx: &'a mut TestAppContext,
    path: &Path,
    core: Core,
) -> (Entity<Home>, &'a mut VisualTestContext) {
    cx.update(snip_ui::init_keyboard);
    let store = store(path);
    let (home, cx) = cx.add_window_view(move |window, cx| {
        Home::new(Arc::new(core), store, |_, _| {}, window, cx).clipboard_with(|| false)
    });
    cx.update(|window, _| window.activate_window());
    draw(cx);
    draw(cx);
    (home, cx)
}

fn open_about<'a>(cx: &'a mut TestAppContext, path: &Path) -> &'a mut VisualTestContext {
    let store = store(path);
    let (_, cx) = cx.add_window_view(move |window, cx| {
        SettingsWindow::new(Arc::new(READY), store, Some(Page::About), window, cx)
    });
    cx.update(|window, _| window.activate_window());
    cx.simulate_resize(size(px(1000.0), px(700.0)));
    draw(cx);
    draw(cx);
    cx
}

/// Lets `time` pass in steps a running job is asked at.
fn pass(cx: &mut VisualTestContext, time: Duration) {
    let step = Duration::from_millis(100);
    for _ in 0..time.as_millis().div_ceil(step.as_millis()) {
        cx.executor().advance_clock(step);
        cx.run_until_parked();
    }
    draw(cx);
}

const MOMENT: Duration = Duration::from_millis(300);

fn there(cx: &mut VisualTestContext, selector: &str) -> bool {
    cx.debug_bounds(leak(selector.to_owned())).is_some()
}

fn now(cx: &mut VisualTestContext) -> Now {
    cx.update(|_, cx| updates::shared(cx).read(cx).now().clone())
}

fn bar(cx: &mut VisualTestContext) -> Option<Now> {
    cx.update(|_, cx| updates::shared(cx).read(cx).bar())
}

fn available() -> State {
    State::Available {
        version: "99.7.1".into(),
        size: 22 * MB,
    }
}

fn downloading(received: u64) -> State {
    State::Downloading {
        version: "99.7.1".into(),
        received,
        size: 22 * MB,
    }
}

fn ready() -> State {
    State::Ready {
        version: "99.7.1".into(),
    }
}

#[gpui::test]
fn restarting_keeps_the_offer_and_only_its_own_failure(cx: &mut TestAppContext) {
    let version = "99.7.1".to_owned();
    for (tag, failed, ready, expected) in [
        ("cancelled", None, false, None),
        (
            "daily",
            Some(FailedJob::Daily {
                version: env!("CARGO_PKG_VERSION").into(),
            }),
            true,
            None,
        ),
        (
            "check",
            Some(FailedJob::Check {
                version: env!("CARGO_PKG_VERSION").into(),
            }),
            false,
            Some(Failed::Check),
        ),
        (
            "old-check",
            Some(FailedJob::Check {
                version: "0.0.1".into(),
            }),
            false,
            None,
        ),
        (
            "download",
            Some(FailedJob::Download {
                version: version.clone(),
            }),
            false,
            Some(Failed::Disk),
        ),
        (
            "already-ready",
            Some(FailedJob::Download {
                version: version.clone(),
            }),
            true,
            None,
        ),
        (
            "install",
            Some(FailedJob::Install {
                version: version.clone(),
            }),
            true,
            Some(Failed::Install),
        ),
        (
            "other",
            Some(FailedJob::Download {
                version: "99.7.0".into(),
            }),
            true,
            None,
        ),
    ] {
        let (updater, _dir, path) = world(cx, tag, Some("on"));
        updater.get().saved = Some(Snapshot {
            state: if failed.is_some() {
                State::Failed {
                    reason: Failure::Disk,
                }
            } else {
                State::Cancelled
            },
            offer: Some(Known {
                version: version.clone(),
                size: 22 * MB,
                ready,
            }),
            failed,
        });
        let cx = open_about(cx, &path);
        pass(cx, MOMENT);
        let offer = if ready {
            Now::Ready {
                version: version.clone().into(),
            }
        } else {
            Now::Available {
                version: version.clone().into(),
                size: Some(22 * MB),
            }
        };
        assert_eq!(
            now(cx),
            expected.map_or_else(|| offer.clone(), Now::Failed),
            "{tag}"
        );
        if expected != Some(Failed::Install) {
            assert_eq!(bar(cx), Some(offer), "{tag}");
        }
        click(cx, setting_selector(BUTTON));
        pass(cx, MOMENT);
        let action = match expected {
            Some(Failed::Check) => "check",
            _ if ready => "install 99.7.1",
            _ => "download 99.7.1",
        };
        assert_eq!(updater.started(), [action], "{tag}");
    }
}

#[gpui::test]
fn a_clock_rollback_makes_both_last_looks_due(cx: &mut TestAppContext) {
    let (updater, _dir, path) = world(cx, "rollback", Some("on"));
    updater.get().checked = Some(TODAY + 1);
    let (_, cx) = open_home(cx, &path, READY);
    pass(cx, updates::QUIET + MOMENT);
    assert_eq!(updater.started(), ["daily"]);
    updater.ends(1, None);
    pass(cx, MOMENT);
    updater.get().now = TODAY - 1;
    cx.deactivate_window();
    cx.update(|window, _| window.activate_window());
    pass(cx, updates::QUIET + MOMENT);
    assert_eq!(updater.started(), ["daily", "daily"]);
}

#[test]
fn both_windows_explain_open_pictures_and_clips() {
    let picture = Now::WaitingForPicture {
        version: "99.7.1".into(),
    };
    assert_eq!(picture.title(), "Save or close your open pictures first");
    assert_eq!(
        picture.line(),
        "Close any pins. Facet 99.7.1 installs after that."
    );
    let recording = Now::WaitingForRecording {
        version: "99.7.1".into(),
    };
    assert_eq!(
        recording.title(),
        "Facet 99.7.1 installs when your recording ends"
    );
    assert_eq!(
        recording.line(),
        "It waits by itself. An open clip counts too."
    );
}

/// A `Consent` is what starting the updater takes, and only the word "on" in a file that
/// reads well gives one.
#[test]
fn only_the_word_on_in_the_file_lets_the_updater_start() {
    assert!(Consent::read(None).is_none());
    let (_dir, path) = common::scratch("updates", "consent", None);
    assert!(Consent::read(Some(&path)).is_none(), "no file");
    for no in [
        "",
        "[general]\nonline = \"ask\"\n",
        "[general]\nonline = \"off\"\n",
        "[general]\nonline = \"On\"\n",
        "[general]\nonline = \"yes\"\n",
        "[general]\nonline = true\n",
        "[general]\nonline = 1\n",
        "online = \"on\"\n",
        "[general]\nonline = \"on\"\n[broken",
    ] {
        std::fs::write(&path, no).unwrap();
        assert!(Consent::read(Some(&path)).is_none(), "{no}");
    }
    std::fs::write(&path, "[general]\nonline = \"on\"\n").unwrap();
    assert!(Consent::read(Some(&path)).is_some());
}

/// Off or unanswered: the updater never starts and is asked nothing, its files stay unread,
/// however long the windows are open; "Check for updates" opens the website instead.
#[gpui::test]
fn off_or_unanswered_nothing_of_the_updater_is_touched(cx: &mut TestAppContext) {
    for word in [None, Some("off"), Some("later")] {
        let (updater, _dir, path) = world(cx, &format!("off-{word:?}").replace('"', ""), word);
        {
            let (_, cx) = open_home(cx, &path, READY);
            pass(cx, Duration::from_secs(20));
        }
        let cx = open_about(cx, &path);
        pass(cx, Duration::from_secs(20));
        assert_eq!(now(cx), Now::Off);
        click(cx, setting_selector(BUTTON));
        pass(cx, MOMENT);
        let s = updater.get();
        assert_eq!(s.opened, [updates::WEBSITE], "{word:?}");
        assert_eq!((s.started.len(), s.reads, s.cancels), (0, 0, 0), "{word:?}");
    }
}

/// A file that no longer says yes stops the updater even when the window still shows it.
#[gpui::test]
fn a_yes_taken_back_in_the_file_stops_the_next_start(cx: &mut TestAppContext) {
    let (updater, _dir, path) = world(cx, "taken-back", Some("on"));
    updater.get().checked = Some(TODAY);
    let cx = open_about(cx, &path);
    std::fs::write(&path, "[general]\nonline = \"off\"\n").unwrap();
    click(cx, setting_selector(BUTTON));
    pass(cx, MOMENT);
    assert!(updater.started().is_empty());
    assert_eq!(now(cx), Now::Off);
}

/// The question waits for every other bar.
#[gpui::test]
fn the_question_waits_until_nothing_else_needs_saying(cx: &mut TestAppContext) {
    for (paused, setup_done, asked) in [
        (true, true, false),
        (false, false, false),
        (false, true, true),
    ] {
        let (_updater, _dir, path) = world(cx, &format!("order-{paused}-{setup_done}"), None);
        let core = Core {
            paused,
            setup_done,
            recording: false,
        };
        let (_, cx) = open_home(cx, &path, core);
        assert_eq!(there(cx, home::ONLINE_SELECTOR), asked);
        assert_eq!(there(cx, home::PAUSED_SELECTOR), paused);
        assert_eq!(there(cx, home::SETUP_SELECTOR), !setup_done);
    }
}

/// Only an answer is an answer: leaving the question open for any time and closing the
/// window writes nothing, and a second window still asks.
#[gpui::test]
fn the_question_waits_for_an_answer(cx: &mut TestAppContext) {
    let (updater, _dir, path) = world(cx, "waits", None);
    {
        let (_, cx) = open_home(cx, &path, READY);
        assert!(there(cx, home::ONLINE_SELECTOR));
        pass(cx, Duration::from_secs(60));
        assert!(there(cx, home::ONLINE_SELECTOR), "stays after any time");
        assert_eq!(read(&path).general.online, Online::Ask);
        cx.deactivate_window();
        cx.update(|window, _| window.activate_window());
        pass(cx, Duration::from_secs(10));
        assert!(
            there(cx, home::ONLINE_SELECTOR),
            "nor does a look away end it"
        );
        cx.update(|window, _| window.remove_window());
        cx.run_until_parked();
        assert_eq!(
            read(&path).general.online,
            Online::Ask,
            "closing writes nothing"
        );
    }
    let (_, cx) = open_home(cx, &path, READY);
    assert!(
        there(cx, home::ONLINE_SELECTOR),
        "still there in a second window"
    );
    pass(cx, Duration::from_secs(60));
    assert!(there(cx, home::ONLINE_SELECTOR));
    assert_eq!(read(&path).general.online, Online::Ask);
    assert!(updater.started().is_empty());
}

/// Allow turns the switch on, and the first look follows once the window has stayed in
/// front; No thanks leaves it off. Both end the question for good.
#[gpui::test]
fn the_answers_reach_the_settings_and_the_updater(cx: &mut TestAppContext) {
    for (answer, online) in [
        (home::BAR_FIRST_SELECTOR, Online::On),
        (home::BAR_SECOND_SELECTOR, Online::Off),
    ] {
        let (updater, _dir, path) = world(cx, &format!("answer-{online:?}"), None);
        {
            let (_, cx) = open_home(cx, &path, READY);
            assert!(there(cx, home::ONLINE_SELECTOR));
            click(cx, answer);
            pass(cx, MOMENT);
            assert!(!there(cx, home::ONLINE_SELECTOR));
            assert_eq!(read(&path).general.online, online);
            assert!(updater.started().is_empty(), "not at once");
            pass(cx, updates::QUIET);
            let looks: &[&str] = if online == Online::On {
                &["daily"]
            } else {
                &[]
            };
            assert_eq!(updater.started(), looks);
            cx.update(|window, _| window.remove_window());
            cx.run_until_parked();
        }
        let (_, cx) = open_home(cx, &path, READY);
        assert!(!there(cx, home::ONLINE_SELECTOR), "gone for good");
    }
}

#[gpui::test]
fn try_again_asks_anew_after_a_failed_allow(cx: &mut TestAppContext) {
    use std::os::windows::fs::OpenOptionsExt;
    let (_updater, _dir, path) = world(cx, "failed-allow", Some("ask"));
    let (_, cx) = open_home(cx, &path, READY);
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&path)
        .unwrap();
    click(cx, home::BAR_FIRST_SELECTOR);
    pass(cx, MOMENT);
    assert!(there(cx, home::NOT_SAVED_SELECTOR));
    drop(lock);
    click(cx, home::BAR_FIRST_SELECTOR);
    pass(cx, MOMENT);
    assert_eq!(read(&path).general.online, Online::Ask);
    assert!(there(cx, home::ONLINE_SELECTOR));
    click(cx, home::BAR_FIRST_SELECTOR);
    pass(cx, MOMENT);
    assert_eq!(read(&path).general.online, Online::On);
}

/// Using the switch in Settings > About answers the question too, whether left on or turned
/// back off, in the same window and in a later one.
#[gpui::test]
fn the_settings_switch_answers_the_question(cx: &mut TestAppContext) {
    for (clicks, expected) in [(1, Online::On), (2, Online::Off)] {
        let (updater, _dir, path) = world(cx, &format!("question-switch-{expected:?}"), None);
        {
            let first = store(&path);
            let load = path.clone();
            let (main, cx) = cx.add_window_view(move |window, cx| {
                MainWindow::new(
                    Arc::new(READY),
                    first,
                    move || store(&load),
                    Open::Home,
                    window,
                    cx,
                )
            });
            cx.update(|_, cx| cx.set_reduce_motion(true));
            cx.update(|window, _| window.activate_window());
            cx.simulate_resize(View::Home.design_size());
            draw(cx);
            draw(cx);
            assert!(there(cx, home::ONLINE_SELECTOR), "asked before switch");

            cx.update(|window, cx| {
                main.update(cx, |m, cx| {
                    m.go(Open::Settings(Some(Page::About)), window, cx);
                });
            });
            cx.simulate_resize(View::Settings.design_size());
            draw(cx);
            draw(cx);
            for _ in 0..clicks {
                click(cx, setting_selector(SWITCH));
                pass(cx, MOMENT);
            }
            assert_eq!(read(&path).general.online, expected);

            cx.update(|window, cx| main.update(cx, |m, cx| m.show(View::Home, window, cx)));
            cx.simulate_resize(View::Home.design_size());
            draw(cx);
            draw(cx);
            assert!(
                !there(cx, home::ONLINE_SELECTOR),
                "gone on return to Home ({expected:?})"
            );
            cx.update(|window, _| window.remove_window());
            cx.run_until_parked();
        }
        let (_, cx) = open_home(cx, &path, READY);
        assert!(
            !there(cx, home::ONLINE_SELECTOR),
            "gone in a second window ({expected:?})"
        );
        if expected == Online::Off {
            assert!(updater.started().is_empty());
        }
    }
}

/// The look nobody asked for: a day after the last one, with a window in front and nothing
/// being recorded, and not again before the next day.
#[gpui::test]
fn the_daily_look_waits_for_its_day_and_a_quiet_moment(cx: &mut TestAppContext) {
    let recording = Core {
        recording: true,
        ..READY
    };
    for (tag, ago, core, looks) in [
        ("early", DAY - 1, READY, 0),
        ("recording", DAY, recording, 0),
        ("due", DAY, READY, 1),
    ] {
        let (updater, _dir, path) = world(cx, &format!("daily-{tag}"), Some("on"));
        updater.get().checked = Some(TODAY - ago);
        let (_, cx) = open_home(cx, &path, core);
        pass(cx, updates::QUIET - MOMENT);
        assert!(updater.started().is_empty(), "{tag}: too soon");
        pass(cx, MOMENT * 2);
        assert_eq!(updater.started().len(), looks, "{tag}");
        // It says nothing while it runs, and nothing when it fails.
        updater.says(State::Checking);
        pass(cx, MOMENT);
        assert_eq!(now(cx), Now::Unknown, "{tag}");
        // The updater could not write its own time: this copy still asks once.
        updater.ends(1, None);
        cx.deactivate_window();
        cx.update(|window, _| window.activate_window());
        pass(cx, updates::QUIET * 2);
        assert_eq!(updater.started().len(), looks, "{tag}: once");
        assert!(!there(cx, home::UPDATE_SELECTOR), "{tag}");
    }
    let (updater, _dir, path) = world(cx, "daily-away", Some("on"));
    let (_, cx) = open_home(cx, &path, READY);
    cx.deactivate_window();
    pass(cx, updates::QUIET * 2);
    assert!(updater.started().is_empty(), "nobody looks at Facet");
}

#[gpui::test]
fn returning_to_the_foreground_restarts_the_daily_wait(cx: &mut TestAppContext) {
    let (updater, _dir, path) = world(cx, "daily-return", Some("on"));
    let (_, cx) = open_home(cx, &path, READY);
    let brief = Duration::from_millis(100);
    pass(cx, brief);
    cx.deactivate_window();
    pass(cx, updates::QUIET - brief * 2);
    cx.update(|window, _| window.activate_window());
    pass(cx, updates::QUIET - brief);
    assert!(updater.started().is_empty());
    pass(cx, brief + MOMENT);
    assert_eq!(updater.started(), ["daily"]);
}

/// A new version from its news to Setup, by Home's bar, each step on its own click.
#[gpui::test]
fn a_new_version_downloads_and_installs_by_the_bar(cx: &mut TestAppContext) {
    let (updater, _dir, path) = world(cx, "flow", Some("on"));
    let (_, cx) = open_home(cx, &path, READY);
    pass(cx, updates::QUIET + MOMENT);
    updater.ends(0, Some(available()));
    pass(cx, MOMENT);
    assert_eq!(bar(cx).unwrap().title(), "Facet 99.7.1 is out");
    assert_eq!(bar(cx).unwrap().line(), "A 22 MB download.");

    click(cx, home::NEWS_SELECTOR);
    assert_eq!(
        updater.get().opened,
        ["https://github.com/candygoogy/facet/releases/tag/v99.7.1"]
    );

    updater.says(downloading(0));
    click(cx, home::BAR_FIRST_SELECTOR);
    updater.says(downloading(8 * MB));
    pass(cx, MOMENT);
    assert_eq!(bar(cx).unwrap().line(), "8 of 22 MB");
    updater.ends(0, Some(ready()));
    pass(cx, MOMENT);
    assert_eq!(bar(cx).unwrap().title(), "Facet 99.7.1 is ready to install");

    updater.says(State::WaitingForRecording {
        version: "99.7.1".into(),
    });
    click(cx, home::BAR_FIRST_SELECTOR);
    pass(cx, MOMENT);
    assert_eq!(
        bar(cx).unwrap().title(),
        "Facet 99.7.1 installs when your recording ends"
    );
    updater.says(State::Installing {
        version: "99.7.1".into(),
    });
    pass(cx, MOMENT);
    assert_eq!(bar(cx).unwrap().title(), "Installing Facet 99.7.1");
    assert!(!there(cx, home::BAR_FIRST_SELECTOR), "no way back now");
    assert_eq!(
        updater.started(),
        ["daily", "download 99.7.1", "install 99.7.1"]
    );
}

/// The once-a-day look runs unseen, so a click must not get lost behind it.
#[gpui::test]
fn a_click_stops_the_daily_look_and_goes_ahead(cx: &mut TestAppContext) {
    let newer = State::Available {
        version: "99.7.2".into(),
        size: 22 * MB,
    };
    for (tag, code, end, then) in [
        ("stopped", 3, ready(), vec!["daily", "install 99.7.1"]),
        // It found a newer one just before it stopped: the click was for the other.
        ("found", 0, newer, vec!["daily"]),
    ] {
        let (updater, _dir, path) = world(cx, &format!("daily-click-{tag}"), Some("on"));
        {
            let mut s = updater.get();
            s.checked = Some(TODAY - DAY);
            s.last = Some(ready());
        }
        let (_, cx) = open_home(cx, &path, READY);
        pass(cx, updates::QUIET + MOMENT);
        updater.says(State::Checking);
        pass(cx, MOMENT);
        click(cx, home::BAR_FIRST_SELECTOR);
        pass(cx, MOMENT);
        assert!(updater.get().cancels > 0, "{tag}");
        assert_eq!(updater.started(), ["daily"], "{tag}: one job at a time");
        updater.ends(code, Some(end));
        pass(cx, MOMENT);
        assert_eq!(updater.started(), then, "{tag}");
    }
}

/// Home closed and opened again while an installation waits still offers Cancel.
#[gpui::test]
fn a_new_home_shows_the_installation_that_waits(cx: &mut TestAppContext) {
    let (updater, _dir, path) = world(cx, "reopened", Some("on"));
    {
        let mut s = updater.get();
        s.checked = Some(TODAY);
        s.last = Some(ready());
    }
    let (_, first) = open_home(cx, &path, READY);
    pass(first, MOMENT);
    updater.says(State::WaitingForPicture {
        version: "99.7.1".into(),
    });
    click(first, home::BAR_FIRST_SELECTOR);
    pass(first, MOMENT);
    first.update(|window, _| window.remove_window());
    let (_, second) = open_home(cx, &path, READY);
    pass(second, MOMENT);
    assert!(there(second, home::BAR_FIRST_SELECTOR));
}

/// "Not now" hides this version from Home for good, not from Settings, and not the next one.
#[gpui::test]
fn not_now_puts_one_version_away(cx: &mut TestAppContext) {
    let (updater, _dir, path) = world(cx, "not-now", Some("on"));
    {
        let mut s = updater.get();
        s.checked = Some(TODAY);
        s.last = Some(available());
    }
    {
        let (_, cx) = open_home(cx, &path, READY);
        pass(cx, MOMENT);
        click(cx, home::BAR_SECOND_SELECTOR);
        pass(cx, MOMENT);
        assert!(!there(cx, home::UPDATE_SELECTOR));
        assert_eq!(read(&path).general.update_not_now, "99.7.1");
    }
    // The next start of the program.
    let helper = Arc::new(updater.clone());
    cx.update(|cx| updates::share(helper, cx));
    {
        let (_, cx) = open_home(cx, &path, READY);
        pass(cx, MOMENT);
        assert!(!there(cx, home::UPDATE_SELECTOR));
        assert_eq!(now(cx).title(), "Facet 99.7.1 is out", "Settings offers it");
    }
    updater.get().last = Some(State::Available {
        version: "99.7.2".into(),
        size: MB,
    });
    let helper = Arc::new(updater.clone());
    cx.update(|cx| updates::share(helper, cx));
    let (_, cx) = open_home(cx, &path, READY);
    pass(cx, MOMENT);
    assert!(there(cx, home::UPDATE_SELECTOR));
}

/// Starts the download of a known version from Settings.
fn download<'a>(
    cx: &'a mut TestAppContext,
    updater: &Updater,
    path: &Path,
) -> &'a mut VisualTestContext {
    {
        let mut s = updater.get();
        s.checked = Some(TODAY);
        s.last = Some(available());
    }
    let cx = open_about(cx, path);
    pass(cx, MOMENT);
    updater.says(downloading(MB));
    click(cx, setting_selector(BUTTON));
    pass(cx, MOMENT);
    assert_eq!(updater.started(), ["download 99.7.1"]);
    assert_eq!(now(cx).line(), "1 of 22 MB");
    cx
}

#[gpui::test]
fn retry_after_a_missing_offer_checks_first(cx: &mut TestAppContext) {
    let (updater, _dir, path) = world(cx, "offer-gone", Some("on"));
    let cx = download(cx, &updater, &path);
    updater.ends(
        1,
        Some(State::Failed {
            reason: Failure::Changed,
        }),
    );
    pass(cx, MOMENT);
    click(cx, setting_selector(BUTTON));
    pass(cx, MOMENT);
    assert_eq!(updater.started(), ["download 99.7.1", "check"]);
}

/// Turning the switch off cancels the running download and
/// shows off at once; on again, nothing resumes by itself.
#[gpui::test]
fn the_switch_off_cancels_the_download(cx: &mut TestAppContext) {
    let (updater, _dir, path) = world(cx, "switch-off", Some("on"));
    let cx = download(cx, &updater, &path);
    click(cx, setting_selector(SWITCH));
    assert_eq!(now(cx), Now::Off);
    pass(cx, MOMENT);
    assert!(updater.get().cancels > 0);
    assert_eq!(read(&path).general.online, Online::Off);
    updater.ends(3, Some(State::Cancelled));
    pass(cx, MOMENT);
    assert_eq!(now(cx), Now::Off);
    click(cx, setting_selector(SWITCH));
    pass(cx, MOMENT);
    assert_eq!(now(cx), Now::Unknown);
    assert_eq!(updater.started(), ["download 99.7.1"]);
}

#[gpui::test]
fn failed_off_write_stays_off_until_retry(cx: &mut TestAppContext) {
    use std::os::windows::fs::OpenOptionsExt;
    let (updater, _dir, path) = world(cx, "failed-off", Some("on"));
    let cx = download(cx, &updater, &path);
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&path)
        .unwrap();
    click(cx, setting_selector(SWITCH));
    pass(cx, MOMENT);
    assert_eq!(read(&path).general.online, Online::On);
    assert!(updater.get().cancels > 0);
    updater.ends(3, Some(State::Cancelled));
    pass(cx, MOMENT);
    cx.deactivate_window();
    cx.update(|window, _| window.activate_window());
    pass(cx, updates::QUIET + MOMENT);
    assert_eq!(now(cx), Now::Off);
    assert!(there(cx, snip_ui::settings::RETRY_SELECTOR));
    assert_eq!(updater.started(), ["download 99.7.1"]);
    drop(lock);
    click(cx, snip_ui::settings::RETRY_SELECTOR);
    pass(cx, MOMENT);
    assert_eq!(read(&path).general.online, Online::Off);
    assert_eq!(now(cx), Now::Off);
}

#[gpui::test]
fn a_failed_yes_needs_a_new_click(cx: &mut TestAppContext) {
    use std::os::windows::fs::OpenOptionsExt;
    let (_updater, _dir, path) = world(cx, "failed-on", Some("ask"));
    let cx = open_about(cx, &path);
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&path)
        .unwrap();
    click(cx, setting_selector(SWITCH));
    pass(cx, MOMENT);
    assert!(there(cx, snip_ui::settings::PROBLEM_SELECTOR));
    assert!(!there(cx, snip_ui::settings::RETRY_SELECTOR));
    drop(lock);
    click(cx, setting_selector(SWITCH));
    pass(cx, MOMENT);
    assert_eq!(read(&path).general.online, Online::On);
    assert!(!there(cx, snip_ui::settings::PROBLEM_SELECTOR));
}

/// So does one an earlier window left running, even before this one has seen it.
#[gpui::test]
fn the_switch_off_cancels_an_unseen_download(cx: &mut TestAppContext) {
    let (updater, _dir, path) = world(cx, "switch-off-unseen", Some("on"));
    updater.get().checked = Some(TODAY);
    let cx = open_about(cx, &path);
    pass(cx, MOMENT);
    updater.says(downloading(MB));
    click(cx, setting_selector(SWITCH));
    pass(cx, MOMENT);
    assert!(updater.get().cancels > 0);
    assert!(updater.started().is_empty());
    assert_eq!(now(cx), Now::Off);
}

/// Cancel goes back to the offer, once the updater has let go.
#[gpui::test]
fn cancel_goes_back_to_the_offer(cx: &mut TestAppContext) {
    let (updater, _dir, path) = world(cx, "cancel", Some("on"));
    let cx = download(cx, &updater, &path);
    click(cx, setting_selector(BUTTON));
    pass(cx, MOMENT);
    assert!(updater.get().cancels > 0);
    updater.ends(3, Some(State::Cancelled));
    pass(cx, MOMENT);
    assert_eq!(now(cx).title(), "Facet 99.7.1 is out");
    assert_eq!(now(cx).line(), "A 22 MB download.");
}

/// An updater that crashes, or no longer answers, ends in the words of a failure.
#[gpui::test]
fn a_lost_updater_ends_in_failure(cx: &mut TestAppContext) {
    for (tag, code) in [("crashed", Some(-1_073_741_819)), ("silent", None)] {
        let (updater, _dir, path) = world(cx, tag, Some("on"));
        let cx = download(cx, &updater, &path);
        match code {
            Some(code) => {
                updater.ends(code, Some(downloading(MB)));
                pass(cx, MOMENT);
            }
            None => {
                updater.get().status = None;
                pass(cx, Duration::from_secs(9));
                assert_eq!(now(cx).title(), "Downloading Facet 99.7.1");
                pass(cx, Duration::from_secs(2));
                assert_eq!(updater.get().kills, 1);
            }
        }
        assert_eq!(now(cx), Now::Failed(Failed::Download), "{tag}");

        // The same button tries again.
        updater.says(downloading(2 * MB));
        click(cx, setting_selector(BUTTON));
        pass(cx, MOMENT);
        assert_eq!(updater.started().len(), 2, "{tag}");
        assert_eq!(now(cx).line(), "2 of 22 MB", "{tag}");
    }
}

/// "Check for updates" with the switch on: looks, and says how it went.
#[gpui::test]
fn a_check_says_how_it_went(cx: &mut TestAppContext) {
    let (updater, _dir, path) = world(cx, "check", Some("on"));
    updater.get().checked = Some(TODAY - DAY / 2);
    let cx = open_about(cx, &path);
    updater.says(State::Checking);
    click(cx, setting_selector(BUTTON));
    pass(cx, MOMENT);
    assert_eq!(now(cx), Now::Checking);
    click(cx, setting_selector(BUTTON));
    assert_eq!(updater.started(), ["check"], "one at a time");
    updater.ends(
        1,
        Some(State::Failed {
            reason: Failure::Network,
        }),
    );
    pass(cx, MOMENT);
    assert_eq!(now(cx), Now::Failed(Failed::Check));
    assert_eq!(bar(cx), None, "Home says nothing of it");

    updater.says(State::Checking);
    click(cx, setting_selector(BUTTON));
    updater.get().checked = Some(TODAY);
    updater.ends(0, Some(State::UpToDate { checked: TODAY }));
    pass(cx, MOMENT);
    assert_eq!(now(cx), Now::UpToDate);
    let checked = cx.update(|_, cx| updates::shared(cx).read(cx).checked_text());
    assert!(checked.starts_with("Last checked today at "), "{checked}");
    assert!(updater.get().opened.is_empty(), "no website");
}

/// The keyboard keeps its place while the bars change under it: Download's Enter leaves the
/// focus on Cancel, and once no bar is left it is New's.
#[gpui::test]
fn the_focus_follows_the_bars(cx: &mut TestAppContext) {
    let (updater, _dir, path) = world(cx, "focus", Some("on"));
    {
        let mut s = updater.get();
        s.checked = Some(TODAY);
        s.last = Some(available());
    }
    let (_, cx) = open_home(cx, &path, READY);
    pass(cx, MOMENT);
    // Backwards from New: the title bar's menu, then round to Not now, then Download.
    cx.simulate_keystrokes("shift-tab shift-tab shift-tab");
    draw(cx);
    updater.says(downloading(MB));
    press(cx, "enter");
    pass(cx, MOMENT);
    assert_eq!(updater.started(), ["download 99.7.1"]);
    press(cx, "enter");
    pass(cx, MOMENT);
    assert!(updater.get().cancels > 0, "Cancel had the focus");

    // The version is gone meanwhile: so is the bar, and Enter is New's again.
    updater.ends(0, Some(State::UpToDate { checked: TODAY }));
    pass(cx, MOMENT);
    assert!(!there(cx, home::UPDATE_SELECTOR));
    press(cx, "enter");
    cx.run_until_parked();
    assert!(cx.windows().is_empty(), "New took the key");
}
