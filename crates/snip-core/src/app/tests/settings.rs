use super::*;

/// The file did not take a choice: it stays in use however often the same file is read,
/// also with something else Core wrote into it, and a later edit of the file wins.
#[test]
fn a_refused_choice_outlasts_reads_of_the_same_file() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = app_test_path("refused-choice");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("settings.toml");
    let file = |microphone: bool| {
        format!("[general]\nfirst_run_done = true\n[recording]\nmicrophone = {microphone}\n")
    };
    std::fs::write(&path, file(true)).unwrap();
    let mut app = headless_app(&dir);
    // Its read would keep the file from being opened alone.
    drop(app.watcher.take());
    assert!(app.settings.recording.microphone);
    // Read before the choice, and handled after it.
    assert!(app.read_settings_off_thread(Event::SettingsRechecked));
    let late = app.events.recv_timeout(Duration::from_secs(10)).unwrap();
    // Read and write are shared, a rename over it is not.
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(3)
        .open(&path)
        .unwrap();
    app.remember_record_sound(mic(false));
    app.settings_writer.flush();
    drop(held);
    app.handle_event(late);
    while app.settings_reload_pending {
        let event = app.events.recv_timeout(Duration::from_secs(10)).unwrap();
        app.handle_event(event);
    }
    assert!(!app.settings.recording.microphone, "the same file");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), file(true));

    // Two choices of one key, the first taken: that one is no edit of somebody else's.
    app.write_choices(ModeName::Window, false);
    app.settings_writer.flush();
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(3)
        .open(&path)
        .unwrap();
    app.write_choices(ModeName::Freeform, false);
    app.settings_writer.flush();
    drop(held);
    app.on_settings_file_changed();
    assert!(!app.settings.recording.microphone, "Core's own write");
    assert_eq!(app.settings.screenshots.mode, ModeName::Freeform);

    for microphone in [false, true] {
        std::fs::write(&path, file(microphone)).unwrap();
        app.on_settings_file_changed();
    }
    assert!(app.settings.recording.microphone, "a later edit");

    // The file was unreadable throughout the write. Only a change to this key counts.
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&path)
        .unwrap();
    app.remember_record_sound(mic(false));
    app.settings_writer.flush();
    drop(held);
    assert!(!app.settings.recording.microphone);
    app.on_settings_file_changed();
    assert!(!app.settings.recording.microphone, "the last known file");
    std::fs::write(&path, format!("{}fps = 30\n", file(true))).unwrap();
    app.on_settings_file_changed();
    assert!(!app.settings.recording.microphone, "an unrelated edit");
    for microphone in [false, true] {
        std::fs::write(&path, file(microphone)).unwrap();
        app.on_settings_file_changed();
    }
    assert!(app.settings.recording.microphone, "a later microphone edit");
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

/// `facet.exe screenclip on` and `off` take effect at once, in the settings and in what
/// Windows is told, and stay with the next read of the same file.
#[test]
fn screenclip_on_and_off_take_effect_without_a_restart() {
    let dir = app_test_path("screenclip-switch");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("settings.toml");
    std::fs::write(&path, "[general]\nfirst_run_done = true\n").unwrap();
    let mut app = headless_app(&dir);
    app.settings.shortcuts.always_win_shift_s = false;
    for (switch, on) in [(Switch::On, true), (Switch::Off, false), (Switch::On, true)] {
        app.on_command(Command::Screenclip(switch));
        for _ in 0..2 {
            let read = snip_settings::read(&std::fs::read_to_string(&path).unwrap());
            let saved = read.unwrap().settings.shortcuts.always_win_shift_s;
            let used = app.settings.shortcuts.always_win_shift_s;
            let told = screenclip::is_registered(app.system.borrow().store.as_ref());
            assert_eq!((saved, used, told), (on, on, on), "{switch:?}");
            app.on_settings_file_changed();
        }
    }
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_last_tool_that_comes_into_the_file_counts_also_as_the_default() {
    use snip_settings::ToolName;
    let dir = app_test_path("tool-default");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("settings.toml");
    let first_run = "[general]\nfirst_run_done = true\n";
    std::fs::write(&path, first_run).unwrap();
    let mut app = headless_app(&dir);
    app.tools.chose(snip_draw::Tool::Pen);
    app.schedule_tool_write();
    std::fs::write(&path, format!("{first_run}[recording]\nfps = 30\n")).unwrap();
    app.on_settings_file_changed();
    assert!(app.tool_due.is_some(), "another key");
    assert_eq!(app.tools.last_name(), ToolName::Pen);
    let select = format!("{first_run}[screenshots]\nlast_tool = \"select\"\n");
    std::fs::write(&path, &select).unwrap();
    app.on_settings_file_changed();
    assert_eq!(app.tools.last_name(), ToolName::Select);
    assert!(app.tool_due.is_none());

    // Core's own write of a choice is no edit: the next choice still waits.
    app.tools.chose(snip_draw::Tool::Pen);
    app.write_last_tool();
    app.tools.chose(snip_draw::Tool::Blur);
    app.schedule_tool_write();
    app.on_settings_file_changed();
    assert_eq!(app.tools.last_name(), ToolName::Blur);
    app.shutdown();
    drop(app);
    let saved = std::fs::read_to_string(&path).unwrap();
    assert_eq!(saved, select.replace("select", "blur"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_wrong_setting_is_named_once_and_no_other_is_lost() {
    let dir = app_test_path("settings-wrong");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("settings.toml");
    let file = |fps: &str, more: &str| {
        format!(
            "[general]\nfirst_run_done = true\npaused = true\n\
             [screenshots]\nauto_save = false\n{more}[recording]\nauto_save = false\nfps = {fps}\n"
        )
    };
    std::fs::write(&path, file("50", "")).unwrap();
    let mut app = headless_app(&dir);
    assert!(app.is_paused());
    assert!(!app.settings.screenshots.auto_save && !app.settings.recording.auto_save);
    let said = ["Check settings.toml: recording.fps has a wrong value"];
    assert_eq!(app.toasts_said, said);
    // Read again with the same slip: applied, not said again.
    std::fs::write(&path, file("50", "preview_seconds = 9\n")).unwrap();
    app.on_settings_file_changed();
    assert_eq!(app.settings.screenshots.preview_seconds, 9);
    assert_eq!(app.toasts_said, said);
    // A slip in a value in use changes nothing.
    std::fs::write(&path, file("30", "")).unwrap();
    app.on_settings_file_changed();
    std::fs::write(&path, file("\"fast\"", "mode = 1\n")).unwrap();
    app.on_settings_file_changed();
    assert_eq!(app.settings.recording.fps, 30);
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The settings file breaks while Core runs: the last good settings stay and the user
/// hears of it once, only if it still cannot be read at the second look, and again only
/// after a good read. A file caught half-written says nothing.
#[test]
fn a_settings_file_that_breaks_while_core_runs_is_told_once() {
    let dir = app_test_path("settings-breaks");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("settings.toml");
    let good = "[general]\nfirst_run_done = true\n[recording]\nfps = 30\n";
    let write = |app: &mut App, text: &str| {
        std::fs::write(&path, text).unwrap();
        app.on_settings_file_changed();
    };
    // The second is over: whether a second look was due, and it is taken.
    let second_look = |app: &mut App| {
        // SAFETY: our own window, on this thread; it fails when no such timer is set.
        let due = unsafe { KillTimer(Some(app.hwnd), SETTINGS_TIMER) }.is_ok();
        if due {
            app.on_settings_timer();
            loop {
                let event = app.events.recv_timeout(Duration::from_secs(10)).unwrap();
                let looked = matches!(event, Event::SettingsRechecked(_));
                app.handle_event(event);
                if looked {
                    break;
                }
            }
        }
        due
    };
    std::fs::write(&path, good).unwrap();
    let mut app = headless_app(&dir);
    // Its own look at each write, whenever that comes, would set the timer again.
    app.watcher = None;

    // Half-written, whole again before the second is over, or just at the second look.
    write(&mut app, "[general]\nfirst_run_do");
    write(&mut app, good);
    assert!(!second_look(&mut app));
    write(&mut app, "[general]\nfirst_run_do");
    std::fs::write(&path, good).unwrap();
    assert!(second_look(&mut app));
    assert_eq!(app.toasts_said, [""; 0]);

    for spell in 1..=2 {
        write(&mut app, "[recording\nfps = 60\n");
        assert_eq!(app.toasts_said.len(), spell - 1, "not at the first look");
        assert!(second_look(&mut app));
        write(&mut app, "[recording\nfps = 6\n");
        assert!(!second_look(&mut app), "told: nothing more to look for");
        assert_eq!(app.toasts_said, vec![SETTINGS_STAY; spell]);
        assert_eq!(app.settings.recording.fps, 30);
        write(&mut app, good);
    }
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A settings file that cannot be read at the start: nothing is saved by itself, no
/// Windows setting is changed, the file stays as it is and the user hears of it; once it
/// can be read, everything in it counts.
#[test]
fn a_settings_file_that_cannot_be_read_saves_nothing_and_changes_no_windows_setting() {
    #[derive(Clone, Default)]
    struct Shared(Arc<Mutex<Vec<String>>>);
    impl Store for Shared {
        fn read(&self, _: &str, _: &str) -> Option<String> {
            None
        }
        fn write(&mut self, _: &str, value: &str, _: Option<&str>) {
            self.0.lock().unwrap().push(value.to_owned());
        }
    }
    let dir = app_test_path("settings-broken");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("settings.toml");
    let broken = "[screenshots\nauto_save = false\n";
    std::fs::write(&path, broken).unwrap();
    let store = Shared::default();
    let options = Options::headless(Box::new(store.clone()));
    let mut app = App::start_with(path.clone(), dir.join("data"), options).unwrap();
    let s = &app.settings;
    assert!(!s.screenshots.auto_save && !s.recording.auto_save);
    assert!(!s.recording.game_always_save);
    assert_eq!(s.shortcuts, Settings::default().shortcuts);
    assert!(app.first_run_done && !app.is_paused());
    app.reload_settings();
    assert_eq!(app.toasts_said, [SETTINGS_UNREADABLE]);
    app.settings_writer.flush();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), broken);
    assert_eq!(*store.0.lock().unwrap(), [""; 0]);

    std::fs::write(
        &path,
        "[general]\nfirst_run_done = true\npaused = true\nstart_at_sign_in = true\n",
    )
    .unwrap();
    app.on_settings_file_changed();
    assert!(app.is_paused() && app.settings.screenshots.auto_save);
    assert!(
        !store.0.lock().unwrap().is_empty(),
        "Windows' settings follow"
    );
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A look at the settings file that comes back after a newer one was applied is dropped,
/// a failed one too.
#[test]
fn an_older_look_at_the_settings_never_undoes_a_newer_one() {
    let dir = app_test_path("settings-order");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("settings.toml");
    let file = |auto_save: &str| {
        format!("[general]\nfirst_run_done = true\n[screenshots]\nauto_save = {auto_save}\n")
    };
    for older in [file("true"), "[screenshots\n".to_owned()] {
        std::fs::write(&path, file("true")).unwrap();
        let mut app = headless_app(&dir);
        std::fs::write(&path, &older).unwrap();
        assert!(app.read_settings_off_thread(Event::SettingsRechecked));
        let late = app.events.recv_timeout(Duration::from_secs(10)).unwrap();
        std::fs::write(&path, file("false")).unwrap();
        app.on_settings_file_changed();
        app.handle_event(late);
        assert!(!app.settings.screenshots.auto_save, "{older}");
        assert!(!app.settings_failing, "{older}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Pause and the first run's end are kept for the next start while another value of the
/// file is wrong, and that value stays as the user wrote it.
#[test]
fn pause_is_kept_while_another_setting_is_wrong() {
    let dir = app_test_path("settings-wrong-pause");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("settings.toml");
    std::fs::write(&path, "[recording]\nfps = 50 # mine\n").unwrap();
    let mut app = headless_app(&dir);
    app.set_paused(true);
    drop(app);
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("fps = 50 # mine"), "{text}");
    let app = headless_app(&dir);
    assert!(app.is_paused() && app.settings.general.first_run_done);
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

/// "Hide words under pen lines" reaches an open editor at once, a recording or not; the
/// other settings wait for the recording's end.
#[test]
fn the_pen_lines_switch_reaches_editors_during_a_recording() {
    use snip_ipc::{MicState, RecState};
    let dir = app_test_path("pen-hides-recording");
    let _ = std::fs::remove_dir_all(&dir);
    let mut app = headless_app(&dir);
    let editor = Editor::open_with(
        Arc::new(Bitmap::new(snip_geometry::Size { w: 200, h: 100 })),
        None,
        EditorOptions {
            show: false,
            auto_copy: false,
            ..EditorOptions::default()
        },
    )
    .unwrap();
    app.editors.push(editor);
    let mut new = app.settings().clone();
    new.text.pen_hides_words = false;
    assert!(!app.apply(new.clone()).deferred);
    assert!(!app.editors[0].pen_hides());
    app.on_recording_state(RecState::Recording {
        elapsed_ms: 1000,
        mic: MicState::On,
    });
    new.text.pen_hides_words = true;
    assert!(!app.apply(new.clone()).deferred, "nothing else changed");
    assert!(app.editors[0].pen_hides() && app.settings().text.pen_hides_words);
    new.text.pen_hides_words = false;
    new.screenshots.preview_seconds += 1;
    assert!(app.apply(new.clone()).deferred);
    assert!(!app.editors[0].pen_hides());
    assert_ne!(app.settings(), &new);
    app.on_recording_state(RecState::Discarded);
    app.run_pending();
    assert_eq!(app.settings(), &new);
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn success_and_errors_follow_separate_preview_settings() {
    let save_failed = PreviewNote::SaveFailed {
        reason: "the folder is gone".to_owned(),
        kind: SaveFailure::FolderMissing,
    };
    for note in [
        PreviewNote::None,
        PreviewNote::CopyFailed,
        save_failed,
        PreviewNote::MaybeProtected,
    ] {
        for success in [true, false] {
            assert_eq!(
                preview_wanted(&note, &screenshots(success, !success)),
                success == (note == PreviewNote::None),
                "{note:?} success={success}"
            );
        }
    }
}

#[test]
fn install_and_uninstall_keep_all_originals_until_the_last_write_is_checked() {
    for removing in [false, true] {
        struct Cut {
            journal: Vec<u8>,
            values: Values,
        }
        struct Traced {
            file: PathBuf,
            values: Values,
            cuts: Rc<RefCell<Vec<Cut>>>,
        }
        impl Traced {
            fn cut(&self) {
                self.cuts.borrow_mut().push(Cut {
                    journal: std::fs::read(&self.file).unwrap(),
                    values: Values(self.values.0.clone()),
                });
            }
        }
        impl Store for Traced {
            fn read(&self, key: &str, value: &str) -> Option<String> {
                self.values.read(key, value)
            }
            fn write(&mut self, key: &str, value: &str, data: Option<&str>) {
                self.cut();
                self.values.write(key, value, data);
                self.cut();
            }
        }
        let dir = scratch_dir("journal-interruption");
        let file = dir.join("journal.toml");
        let cuts = Rc::new(RefCell::new(Vec::new()));
        let mut original = Values::default();
        original.write(PRINT_SCREEN.key, PRINT_SCREEN.value, Some("1"));
        original.write(STARTUP.key, STARTUP.value, Some("earlier command"));
        original.write(STARTUP.key, "unrelated", Some("untouched"));
        let mut system = System {
            journal: Some(Journal::open(&file).unwrap()),
            store: Box::new(Traced {
                file: file.clone(),
                values: Values(original.0.clone()),
                cuts: Rc::clone(&cuts),
            }),
            apply: true,
            notify_shell: false,
            exited: true,
        };
        let mut settings = Settings::default();
        settings.shortcuts.always_win_shift_s = true;
        settings.screenshots.notification = Notification::Windows;
        settings.shortcuts.take_print_screen = true;
        settings.general.start_at_sign_in = true;
        let status = system.apply_choices(&settings, false);
        assert!(
            matches!(status, Some(AlwaysStatus::NeedsUserStep(_))),
            "removing={removing}"
        );
        let all = std::fs::read(&file).unwrap();
        assert_eq!(
            Journal::open(&file).unwrap().pending().len(),
            10,
            "removing={removing}"
        );
        if removing {
            cuts.borrow_mut().clear();
            crate::cleanup::undo_system_changes(&dir, system.store.as_mut()).unwrap();
            assert!(
                Journal::open(&file).unwrap().pending().is_empty(),
                "removing={removing}"
            );
        }
        drop(system);
        let cuts = cuts.take();
        assert_eq!(cuts.len(), 20, "removing={removing}");
        for (i, mut cut) in cuts.into_iter().enumerate() {
            assert!(
                cut.journal == all,
                "missing original removing={removing} at step {i}"
            );
            std::fs::write(&file, cut.journal).unwrap();
            crate::cleanup::undo_system_changes(&dir, &mut cut.values).unwrap();
            assert!(
                cut.values.0 == original.0,
                "wrong final settings removing={removing} at step {i}"
            );
            assert!(
                Journal::open(&file).unwrap().pending().is_empty(),
                "removing={removing}"
            );
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn refused_choices_are_told_once_until_the_file_text_changes() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = scratch_dir("watch-refused");
    let path = dir.join("settings.toml");
    let original = "[general]\nfirst_run_done = true\n";
    std::fs::write(&path, original).unwrap();
    let mut app = headless_app(&dir);
    drop(app.watcher.take());
    let (mut seen, _) = Seen::at_start(&path);
    let stop = AtomicBool::new(false);
    let reloader = app.settings_reloader();
    for round in 1..=2 {
        // Share reads and writes but refuse the writer's rename.
        let held = std::fs::File::options()
            .read(true)
            .share_mode(3)
            .open(&path)
            .unwrap();
        for _ in 0..4 {
            let choice = !app.settings.screenshots.picker_copy_on_click;
            app.remember_copy_on_click(choice);
            app.settings_writer.flush();
            app.run_pending();
            if let Some(look) = reloader.load(Some((&stop, &mut seen))) {
                app.apply_reloaded_settings(look);
            }
            assert_eq!(app.settings.screenshots.picker_copy_on_click, choice);
        }
        drop(held);
        assert_eq!(app.toasts_said, vec![SETTINGS_NOT_SAVED; round]);
        if round == 1 {
            std::fs::write(&path, format!("{original}# edited\n")).unwrap();
            app.apply_reloaded_settings(reloader.load(Some((&stop, &mut seen))).unwrap());
        }
    }
    drop(app);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_return_to_the_same_file_after_a_local_choice_counts() {
    let dir = scratch_dir("watch-local");
    let path = dir.join("settings.toml");
    let original =
        "[general]\nfirst_run_done = true\n[screenshots]\npicker_copy_on_click = false\n";
    std::fs::write(&path, original).unwrap();
    let mut app = headless_app(&dir);
    // Drive the settled callback ourselves, independently of notification timing.
    drop(app.watcher.take());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    let (mut seen, _) = Seen::at_start(&path);
    let stop = AtomicBool::new(false);
    let reloader = app.settings_reloader();
    let mut changed = || reloader.load(Some((&stop, &mut seen)));
    assert!(changed().is_none());

    assert!(!app.settings.screenshots.picker_copy_on_click);
    app.remember_copy_on_click(true);
    app.settings_writer.flush();
    assert!(app.settings.screenshots.picker_copy_on_click);
    let written = std::fs::read_to_string(&path).unwrap();
    let read = snip_settings::read(&written).unwrap();
    assert!(read.settings.screenshots.picker_copy_on_click);
    std::fs::write(&path, original).unwrap();
    if let Some(look) = changed() {
        app.apply_reloaded_settings(look);
    }
    let kept_local = app.settings.screenshots.picker_copy_on_click;
    assert!(changed().is_none());
    drop(app);
    let _ = std::fs::remove_dir_all(dir);
    assert!(
        !kept_local,
        "Core ignored the user's return to the original file"
    );
}

/// The newest look at the settings file, begun after `write_gen` writes of Core's.
fn newest_look(app: &App, write_gen: u64, settings: Settings) -> SettingsLook {
    SettingsLook {
        write_gen,
        order: app.settings_looks.fetch_add(1, Ordering::AcqRel),
        found: SettingsFound::Good(Box::new(settings.into()), Arc::default()),
    }
}

/// A stale off-thread settings snapshot (from an earlier write generation) must never
/// overwrite a newer in-memory Core write, while a matching generation applies cleanly.
#[test]
fn apply_reloaded_settings_rejects_stale_write_generation() {
    let dir = scratch_dir("stale-gen");
    let path = dir.join("settings.toml");
    std::fs::write(&path, "[screenshots]\ncopied_toast = true\n").unwrap();
    let options = Options::headless(Box::new(Values::default()));
    let mut app = App::start_with(path.clone(), dir.join("data"), options).unwrap();
    assert!(app.settings.screenshots.copied_toast);

    // Simulate Core updating a setting in memory and queueing the write (write_gen -> 1).
    app.settings.screenshots.copied_toast = false;
    app.write_setting("screenshots", "copied_toast", "false", |s| {
        !s.screenshots.copied_toast
    });
    assert_eq!(app.settings_write_gen.load(Ordering::Acquire), 1);

    // A stale off-thread snapshot taken at write_gen 0 still says copied_toast = true.
    let mut stale = Settings::default();
    stale.screenshots.copied_toast = true;
    let look = newest_look(&app, 0, stale.clone());
    assert!(!app.apply_current_settings(look), "the pipe reads it again");
    assert!(!app.settings_reload_pending, "and nobody else");
    app.apply_reloaded_settings(newest_look(&app, 0, stale));
    assert!(
        !app.settings.screenshots.copied_toast,
        "stale snapshot must not revert Core's newer in-memory setting"
    );
    assert!(app.settings_reload_pending);

    // Once a snapshot matching write_gen 1 arrives, it applies cleanly.
    let mut fresh = Settings::default();
    fresh.screenshots.copied_toast = false;
    fresh.screenshots.auto_copy_edits = !app.settings.screenshots.auto_copy_edits;
    let expected_auto_copy = fresh.screenshots.auto_copy_edits;
    assert!(app.apply_current_settings(newest_look(&app, 1, fresh)));
    assert_eq!(app.settings.screenshots.auto_copy_edits, expected_auto_copy);

    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}
