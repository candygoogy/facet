//! Building the App.

use super::*;

/// A name for this run of Core, different from every earlier run's: the process id and the
/// start time. Hex digits and a dash, so it never holds the click arguments' `:`.
fn session_name() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!(
        "{:x}-{:x}",
        std::process::id(),
        nanos & u128::from(u64::MAX)
    )
}

impl App {
    /// Starts Core with the given parts ([`Options::core`] in the product): settings from
    /// `settings_path`, the journal in `data_dir`. A settings file that is missing or cannot
    /// be read gives the defaults; Core never stops for it.
    ///
    /// First run is decided here, once, from the file as it is before anything
    /// writes it ([`snip_settings::first_run`]). Until it is done Core takes no key, changes
    /// no Windows setting and starts the first-run page (`facet-ui.exe first-run`); captures
    /// asked for by command line still work.
    pub fn start_with(
        settings_path: PathBuf,
        data_dir: PathBuf,
        options: Options,
    ) -> Result<App, WinError> {
        // Where the start's time goes, for the `Core started` line.
        let begun = Instant::now();
        let (mut renderer_ms, mut overlay_ms) = (None, None);
        let Options {
            keys,
            windows,
            store,
            system_changes,
            freeze,
            tray: tray_factory,
            ran_before,
            first_run_page,
            ui,
            notifier,
            video,
            core_pipe,
            reveal,
            copy_file,
            display_hold,
            full_screen_check,
            session_locked,
            session_notices,
        } = options;
        let _ = std::fs::create_dir_all(&data_dir);
        crate::record_flow::sweep_temporary_soon(&data_dir);
        let settings_dir = settings_path.parent().map(Path::to_path_buf);
        if let Some(dir) = &settings_dir {
            let _ = std::fs::create_dir_all(dir);
        }
        if windows {
            snip_win::set_dpi_awareness()?;
        }
        let hwnd = create_core_window()?;
        // SAFETY: our own window, on this thread; no callback, so WM_TIMER is posted to it.
        // If it fails, the sweeps at start and at each recording still run.
        unsafe {
            SetTimer(
                Some(hwnd),
                SWEEP_TIMER,
                crate::record_flow::SWEEP_EVERY.as_millis() as u32,
                None,
            )
        };
        let (tx, events) = mpsc::channel();
        let mailbox = Mailbox {
            tx,
            hwnd: hwnd.0 as isize,
            watch: Watch::default(),
        };

        let session = session_name();
        let audio_start = crate::vblank_guard::qpc_now();
        let video_mailbox = mailbox.clone();
        let notifier = {
            let (mb, refused) = (mailbox.clone(), mailbox.clone());
            notifier(
                &data_dir,
                &session,
                Arc::new(move |args: String| mb.send(Event::Notification(args))),
                Box::new(move |n| refused.send(Event::NotificationReturned(n))),
            )
        };

        let AtStart {
            baseline,
            settings,
            first_run_done,
            last_tool,
            mut file,
        } = settings_at_start(&settings_path, ran_before);
        let settings_unreadable = file.unreadable.is_some();
        let journal_path = data_dir.join("journal.toml");
        // The recording helper is told the folders this run uses (the old snip ones while
        // they cannot move): it never looks for them itself.
        let helper_folders = crate::video_helper::folder_args(&data_dir, &settings_path);
        let journal = match Journal::open(&journal_path) {
            Ok(j) => Some(j),
            Err(e) => {
                error!("journal: cannot open: {e}; Windows settings are left alone");
                None
            }
        };
        if !system_changes {
            info!("system changes off: no Windows setting is changed");
        }
        let system = System {
            journal,
            store,
            apply: system_changes,
            notify_shell: windows,
            exited: false,
        };
        let system = Rc::new(RefCell::new(system));

        // One renderer, one graphics device, for the overlay and every editor window (a second device cost ~25 MB and ~30 ms of the start).
        let (overlay, renderer) = if windows {
            let made = snip_win::monitors().and_then(|layout| {
                let t = Instant::now();
                let renderer = Rc::new(Renderer::new(snip_render::Backend::Hardware)?);
                renderer_ms = Some(ms_since(t));
                let t = Instant::now();
                let mut overlay = Overlay::prepare_on(&layout, Rc::clone(&renderer))?;
                overlay_ms = Some(ms_since(t));
                let mb = mailbox.clone();
                overlay.set_on_activation_change(move |_| {
                    mb.send(Event::OverlayActivationChanged);
                });
                Ok((overlay, renderer))
            });
            match made {
                Ok((o, r)) => (Some(o), Some(r)),
                Err(e) => {
                    // SAFETY: our own window, made above on this thread.
                    let _ = unsafe { DestroyWindow(hwnd) };
                    return Err(e);
                }
            }
        } else {
            (None, None)
        };

        let mb = mailbox.clone();
        let settings_writer = snip_settings::Writer::start(settings_path.clone(), move || {
            mb.send(Event::Call(Box::new(App::tell_not_saved)));
        });
        let frame_memory = FrameMemory::new(baseline.as_ref().and_then(SettingsRead::frame_style));
        if let Some(reading) = baseline {
            settings_writer.observed(reading);
        }
        let settings_write_gen = Arc::new(AtomicU64::new(0));
        let settings_looks = Arc::new(AtomicU64::new(1));
        let watcher = {
            let mb = mailbox.clone();
            let reloader = SettingsReloader {
                path: settings_path.clone(),
                flusher: settings_writer.flusher(),
                write_gen: Arc::clone(&settings_write_gen),
                looks: Arc::clone(&settings_looks),
            };
            SettingsWatcher::start(&settings_path, move |stop, seen| {
                if let Some(look) = reloader.load(Some((stop, seen)))
                    && !stop.load(Ordering::Acquire)
                {
                    mb.send(Event::SettingsLoaded(look));
                }
            })
        };
        let (watcher, mut reread) = match watcher {
            Some((watcher, read)) => (Some(watcher), read),
            None => {
                warn!("settings: the folder cannot be watched; changes need a restart");
                let read = std::fs::read_to_string(&settings_path).ok().map(Arc::from);
                (None, read)
            }
        };

        // Pause outlasts a restart: Core starts paused when it was paused as it ended.
        let paused = settings.general.paused;
        let mut pins = PinManager::new(PinOptions::default());
        pins.set_hint_shown(settings.screenshots.pin_hint_shown);
        let mut app = App {
            tools: ToolMemory::new(
                settings.screenshots.start_tool,
                settings.screenshots.last_tool,
            ),
            tool_due: None,
            settings_writer,
            microphone_at: audio_start,
            system_sound_at: audio_start,
            settings_write_gen,
            settings_looks,
            settings_look: 0,
            settings_reload_pending: false,
            settings_path,
            settings,
            remembered: None,
            paused,
            use_keys: keys,
            #[cfg(test)]
            ignore_system_closes: false,
            first_run_done,
            ui,
            freeze,
            tray_factory,
            tray: None,
            tray_menu: None,
            ui_warmed: false,
            tray_menu_slot: HostSlot::default(),
            pin_menu: None,
            pin_menu_slot: HostSlot::default(),
            system,
            events,
            mailbox,
            hwnd,
            display_notify: None,
            #[cfg(test)]
            toasts_said: Vec::new(),
            #[cfg(test)]
            test_cards: None,
            #[cfg(test)]
            test_toast: None,
            #[cfg(test)]
            test_save_elsewhere: None,
            keys: Keys::default(),
            applied: Applied::default(),
            deferred: None,
            key_registrations: 0,
            watcher,
            overlay,
            preview: None,
            toast: None,
            toast_slot: HostSlot::default(),
            card_slot: HostSlot::default(),
            waiting: Waiting::default(),
            window_copy: WindowCopyWatch::default(),
            window_copy_hidden: None,
            clipboard_listening: false,
            stage: Stage::Idle,
            reading: None,
            saver: None,
            last: None,
            next_capture: 1,
            next_clip: CLIP_IDS,
            newest_clip: 0,
            captures_started: 0,
            last_ignored_trigger: None,
            delay_pending: Arc::default(),
            delay_cancel: None,
            delay_id: 0,
            locked: None,
            session_locked,
            session_notices,
            session_notices_come: false,
            session_refused: 0,
            held: Held::default(),
            settings_unreadable,
            open_with: Default::default(),
            settings_read: !settings_unreadable,
            tool_said: (last_tool, None),
            frame_memory,
            settings_failing: false,
            unreadable_told: false,
            settings_text: Arc::default(),
            not_saved_told: false,
            pause_chosen: false,
            wrong_told: Vec::new(),
            wrong_lines: Vec::new(),
            closed: Vec::new(),
            #[cfg(test)]
            fail_read: false,
            settings_retries: 0,
            trigger_at: None,
            hook_ms: None,
            last_hook_trigger: [None; 3],
            routing: RoutingState::default(),
            #[cfg(test)]
            routing_probe: None,
            warm: Warm::default(),
            spare_pictures: None,
            warm_fs_check: None,
            idle_trim: IdleTrim::default(),
            prefix_warm: PrefixWarm::default(),
            editors: Vec::new(),
            pins,
            pin_delivery: None,
            instant_delivery: None,
            woken: false,
            pin_flattens: Vec::new(),
            pin_saves: Vec::new(),
            next_pin_save: 0,
            unsaved_round: None,
            device_retry: DeviceRetry::default(),
            device_generation: renderer.as_ref().map_or(0, |r| r.generation()),
            renderer,
            notifier,
            kept: KeptCaptures::default(),
            session,
            recorder: {
                let mb = video_mailbox;
                Recorder::new(
                    video,
                    core_pipe,
                    helper_folders,
                    Arc::new(move |e| mb.send(Event::Video(e))),
                )
            },
            png_copies: Rc::new(PngCopies::new(&data_dir)),
            data_dir,
            clips: std::collections::VecDeque::new(),
            clip_card: None,
            reveal,
            copy_file,
            display_hold,
            display_held: false,
            full_screen_check,
            active_window_frame: if windows {
                crate::window_copy::active_window_frame
            } else {
                |_| None
            },
            copy_image: Box::new(copy_capture),
            quit: false,
            update_quit: false,
        };
        let made_ms = ms_since(begun);
        let t = Instant::now();
        app.install_keys();
        let keys_ms = ms_since(t);
        app.apply_system();
        app.sync_clipboard_listener();
        app.sync_tray();
        // Pick up writes between settings_at_start and watch registration. Keep the
        // first reading on error, just as when the watch could not be started.
        if let Some(text) = file.take_unchanged(&mut reread) {
            // These values are already in use and observed by the writer.
            app.settings_text = text;
        } else if let Some((read, text)) = file.after_watch(reread) {
            app.keep_reading(read, text);
        }
        let t = Instant::now();
        app.prepare_transients();
        let transients_ms = ms_since(t);
        let t = Instant::now();
        if app.overlay.is_some() {
            app.warm_overlay("start");
        }
        let warm_ms = ms_since(t);
        app.start_zones();
        app.schedule_idle_trim();
        SYSTEM.set(Some(Rc::clone(&app.system)));
        MAILBOX.set(Some(app.mailbox.clone()));
        NOTICE_GATE.set(app.notifier.as_ref().and_then(|n| n.gate()));
        SETTINGS_FLUSH.set(Some(app.settings_writer.flusher()));
        // Lock, unlock and disconnect notices for the hidden window (WM_WTSSESSION_CHANGE);
        // power and display broadcasts reach it anyway.
        // Unregistered before the window is destroyed.
        app.watch_the_session();
        // The display turning off (WM_POWERBROADCAST, PBT_POWERSETTINGCHANGE) stops a
        // recording. Only a later return to on may retry a graphics device.
        // A run without windows leaves it out: registering reports the state at once, and
        // with the PC's display off every card of a headless test would wait for it.
        if windows {
            // SAFETY: our own window, on this thread. The call only reads the static GUID.
            // We unregister the notification before destroying this window.
            match unsafe {
                RegisterPowerSettingNotification(
                    HANDLE(app.hwnd.0),
                    &GUID_SESSION_DISPLAY_STATUS,
                    DEVICE_NOTIFY_WINDOW_HANDLE,
                )
            } {
                Ok(h) => app.display_notify = Some(h),
                Err(e) => warn!("display notices: cannot register ({e})"),
            }
        }
        // After the lock state is known: on the lock screen these wait too.
        app.tell_wrong(&file.wrong);
        match file.unreadable {
            Some(Unreadable::Broken) => app.tell_unreadable(),
            // Tried again for a second before the user hears of it.
            Some(Unreadable::Refused) => app.reload_settings(),
            None => {}
        }
        // After the notices above: a lock from here on stops the recording found.
        app.recorder.ask();
        // A slow graphics warm-up is not a hung capture. Arm every mailbox clone
        // together before announcing that Core can take the first command.
        app.mailbox.watch.start(hwnd);
        // SAFETY: our own window, on this thread; the title is a static string.
        let _ = unsafe { SetWindowTextW(app.hwnd, READY_TITLE) };
        if !app.first_run_done && first_run_page {
            app.open_ui(UiWindow::FirstRun);
        }
        // From the process's creation: the loader, `main`'s checks and logging come before.
        let since_process_ms = snip_win::process_created_unix_us().and_then(|created| {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .ok()?
                .as_micros();
            Some(now.checked_sub(created)? as f64 / 1000.0)
        });
        info!(
            run = run_token(),
            version = env!("CARGO_PKG_VERSION"),
            keys = app.use_keys,
            windows = app.overlay.is_some(),
            first_run_done = app.first_run_done,
            renderer_ms,
            overlay_ms,
            made_ms,
            keys_ms,
            transients_ms,
            warm_ms,
            start_ms = ms_since(begun),
            since_process_ms,
            "Core started"
        );
        Ok(app)
    }
}
