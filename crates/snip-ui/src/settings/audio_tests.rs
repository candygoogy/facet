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
            Request::SettingsStatus(audio) => audio.system_sound.is_none_or(|click| click.value),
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
fn shortcut_changes_reach_core_in_click_order_even_if_resume_runs_first(cx: &mut TestAppContext) {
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
    model.update(cx, |m, cx| m.queue(Change::Online(false), cx));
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
fn microphone_off_is_sent_before_pending_writes_finish(cx: &mut TestAppContext) {
    for (tag, pending_home) in [("answer-audio", true), ("ahead", false)] {
        let (store, dir) = test_store(tag);
        let home = pending_home.then(|| cx.update(crate::home::OnlineWrite::begin));
        let core = Arc::new(Heard::default());
        let model = cx.update(|cx| Model::for_window(core.clone(), store, cx));
        let off = snip_ipc::AudioChoice::now(false);
        model.update(cx, |m, cx| {
            if !pending_home {
                m.writing = Some(vec![]);
                m.queue(Change::SystemSound(snip_ipc::AudioChoice::now(true)), cx);
            }
            m.queue(Change::Microphone(off), cx);
        });
        cx.run_until_parked();
        let heard = core.0.lock().unwrap().clone();
        let expected = snip_ipc::AudioChanges {
            microphone: Some(off),
            system_sound: None,
        };
        assert_eq!(heard, [expected], "{tag}");
        if pending_home {
            assert!(cx.read(|cx| model.read(cx).writing.is_some()));
            drop(home);
            cx.run_until_parked();
            assert!(cx.read(|cx| model.read(cx).writing.is_none()));
        } else {
            cx.read(|cx| assert_eq!(model.read(cx).queued.len(), 2, "written after it"));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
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
    cx.simulate_resize(size(px(1000.), px(1150.)));
    draw(cx);
    model.update(cx, |m, _| {
        m.open_with = Some(OpenWithState::Failed);
        m.writing = Some(vec![Change::Online(false)]);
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
fn open_with_queries_when_status_arrives_before_general_draws(cx: &mut TestAppContext) {
    use snip_ipc::OpenWithState;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountExplorer(Arc<AtomicUsize>);
    impl CoreLink for CountExplorer {
        fn send(&self, request: Request) -> Result<Reply, IpcError> {
            if matches!(request, Request::OpenWithStatus { .. }) {
                self.0.fetch_add(1, Ordering::Relaxed);
                return Ok(Reply::OpenWith {
                    state: OpenWithState::On,
                });
            }
            Fake.send(request)
        }
        fn start_if_needed(&self) -> bool {
            false
        }
    }

    let (store, dir) = test_store("open-with-page-switch");
    cx.update(|cx| cx.set_reduce_motion(true));
    let asks = Arc::new(AtomicUsize::new(0));
    let (view, cx) = cx.add_window_view(|w, cx| {
        SettingsWindow::new(
            Arc::new(CountExplorer(Arc::clone(&asks))),
            store,
            Some(Page::Shortcuts),
            w,
            cx,
        )
    });
    let model = cx.read(|cx| view.read(cx).model.clone());
    cx.simulate_resize(size(px(1000.), px(1150.)));
    crate::widgets::draw(cx);
    assert_eq!(asks.load(Ordering::Relaxed), 0);

    for (ix, via_entered) in [(1, false), (2, true)] {
        if via_entered {
            view.update(cx, |v, cx| {
                model.update(cx, |m, _| m.held_replies = None);
                v.show_page(Page::Shortcuts, cx);
            });
            crate::widgets::draw(cx);
            view.update(cx, |v, cx| {
                v.left(cx);
                v.show_page(Page::General, cx);
            });
        }
        cx.update(|window, cx| {
            model.update(cx, |m, _| {
                m.open_with = Some(OpenWithState::Pending);
                m.held_replies = Some(vec![]);
            });
            view.update(cx, |v, cx| {
                if via_entered {
                    v.entered(window, cx)
                } else {
                    v.show_page(Page::General, cx)
                }
            });
            model.update(cx, |m, cx| {
                m.held_replies = None;
                let req = m.audio_request;
                let reply = Fake.send(Request::Status).unwrap();
                m.receive_status(
                    req,
                    Some(SettingsStatus {
                        reply,
                        deferred: false,
                    }),
                    cx,
                );
                m.held_replies = Some(vec![]);
            });
        });
        cx.run_until_parked();
        assert_eq!(
            asks.load(Ordering::Relaxed),
            ix,
            "via_entered={via_entered}"
        );
        assert_eq!(
            cx.read(|cx| model.read(cx).open_with),
            Some(OpenWithState::On)
        );
    }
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
