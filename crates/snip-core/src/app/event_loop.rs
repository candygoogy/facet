//! The message loop: waiting, frames, pumping and the end.

use super::*;

/// The longest wait for a display to take an animation frame; past it the frame is painted
/// anyway, so an animation always ends. Displays take frames at 60 Hz or faster, so this is
/// only reached when a swap chain stops signalling.
const FRAME_WAIT_LIMIT_MS: u32 = 50;

/// The wait between two looks at a readback when nothing animates to turn the loop. The
/// standard library's sleep uses a high-resolution timer, so this is not rounded up to the
/// 15.6 ms system tick.
const READ_POLL: Duration = Duration::from_millis(1);
/// How long after a confirmed capture's GPU copy starts `App::run` yields instead of sleeping
/// [`READ_POLL`]: discrete GPUs finish a selection `CopySubresourceRegion` in ~0.1–0.3 ms,
/// whereas `sleep(1 ms)` adds 1–2 ms to `confirm_to_clipboard_ms`.
const FAST_READ_POLL_WINDOW: Duration = Duration::from_millis(2);

/// High-frequency pointer messages whose per-packet `App::drain()` is deferred to the end of
/// the `PeekMessageW` burst loop in [`App::animation_turn`] and [`App::pump`].
fn is_high_freq_pointer_msg(msg: u32) -> bool {
    matches!(msg, WM_INPUT | WM_MOUSEMOVE | WM_SETCURSOR)
}

/// How `App::run` paces between non-blocking GPU readback polls when nothing is animating.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReadPoll {
    Yield,
    Sleep(Duration),
    /// Wait for a message, at most this many milliseconds: the copy thread's wake ends it.
    Wait(u32),
}

/// How long the loop waits for the copy thread's wake at most: it always comes, so this only
/// bounds a turn of the loop (and lets [`READ_LIMIT`] be looked at).
const COPY_WAIT_MS: u32 = 20;

/// `copying`: the copy thread copies the picture and wakes the loop when done (and when the
/// clipboard's block is written), so past the first [`FAST_READ_POLL_WINDOW`] the loop sleeps
/// until then. Within it the loop yields, which notices a short copy a little sooner than a
/// wake does (measured); the graphics card's own copy has no event to wait on at all.
fn read_poll_mode(reading_elapsed: Option<Duration>, copying: bool) -> ReadPoll {
    if reading_elapsed.is_some_and(|e| e < FAST_READ_POLL_WINDOW) {
        ReadPoll::Yield
    } else if copying {
        ReadPoll::Wait(COPY_WAIT_MS)
    } else {
        ReadPoll::Sleep(READ_POLL)
    }
}

impl App {
    /// Runs this thread's messages until `quit` or the end of the session, then cleans up.
    ///
    /// While the overlay, the corner preview or the toast animates, the loop also waits for
    /// their displays to take the next frame (see [`App::animation_turn`]); otherwise it
    /// only waits for messages. A capture's picture is taken from the graphics card on the
    /// first turn it is ready ([`App::poll_reading`]); with nothing animating, the loop looks
    /// again every [`READ_POLL`] meanwhile, or sleeps until the copy thread wakes it once
    /// that copies the picture ([`read_poll_mode`]). So does a scan's on the overlay
    /// ([`Overlay::poll_text`]). Its toast and card show on turns of their own,
    /// once the copy has answered, over the overlay's exit fade ([`next_show`]).
    pub fn run(&mut self) {
        // Run after the launch command. No registry access on the capture thread.
        if !cfg!(any(test, feature = "test-hooks")) {
            self.open_with.notify = Some(self.handle());
            self.handle().post(|app| {
                if !app.settings_unreadable {
                    app.open_with.apply(Some(app.settings.general.open_with));
                }
            });
        }
        // A key's trigger waits for this thread to take it up, so under load (a build on
        // every core) it should not queue behind normal threads. ABOVE_NORMAL, one step:
        // this thread also paints and follows drags, and raising it further would let a
        // long paint hold off other normal programs' threads. It costs nothing while it
        // waits, which is all it does between messages and frames. A failure leaves the
        // normal priority. Only the real loop raises it; tests call `run_pending`.
        // SAFETY: the pseudo-handle of this thread.
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
        let mut msg = MSG::default();
        let mut waits = Vec::new();
        while !self.quit {
            self.watch_work(Work::FRAME);
            self.woken = false;
            self.poll_reading(false);
            self.poll_pin_flattens();
            // Scan text's pixels, read back the same way, go to the recogniser.
            if let Some(overlay) = self.overlay.as_mut() {
                overlay.poll_text();
            }
            self.show_waiting();
            if self.collect_frame_waits(&mut waits) {
                if !self.animation_turn(&waits) {
                    break;
                }
                continue;
            }
            let text_reading = self.overlay.as_ref().is_some_and(Overlay::text_reading);
            if self.reading.is_some() || text_reading || !self.pin_flattens.is_empty() {
                // Nothing animates to turn the loop: answer what waits, then look again.
                if !self.pump() {
                    break;
                }
                // Only the capture's copy wakes the loop; the others are looked at again.
                let copying = self.reading.as_ref().is_some_and(Reading::copying)
                    && !text_reading
                    && self.pin_flattens.is_empty();
                let elapsed = self.reading.as_ref().map(|r| r.started.elapsed());
                match read_poll_mode(elapsed, copying) {
                    ReadPoll::Yield => std::thread::yield_now(),
                    ReadPoll::Sleep(d) => std::thread::sleep(d),
                    // A wake (the copy thread's, perhaps) was taken by `pump` after this
                    // turn's look: a wait would not see it again, so look once more.
                    ReadPoll::Wait(_) if self.woken => {}
                    ReadPoll::Wait(ms) => {
                        let waiting = crate::turn_watch::wait_begins();
                        // A wake posted since the last look is still queued and ends it at
                        // once.
                        let _ = self.wait_messages(ms);
                        crate::turn_watch::wait_ends(waiting);
                    }
                }
                // The lens's moment, if it came meanwhile: a look, no wait (a wait above
                // took it already).
                if self.lens_clock_set() {
                    let _ = self.wait_messages(0);
                }
                continue;
            }
            if self.next_waiting().is_some() {
                // More to show and nothing animates: look at the queue without waiting.
                if !self.pump() {
                    break;
                }
                continue;
            }
            // Wake when the toast's hold ends unless a message wakes the loop sooner.
            if let Some(leave_at) = self.toast.as_ref().and_then(Toast::hold_ends_at) {
                let ms = snip_render::window::hold_wait_ms(leave_at, Instant::now());
                let wait = self.wait_messages(ms);
                if wait == WAIT_TIMEOUT {
                    let late = Instant::now().saturating_duration_since(leave_at);
                    if late > TOAST_LATE {
                        warn!(
                            late_ms = late.as_millis(),
                            "transient: the toast leaves late"
                        );
                    }
                }
                if !self.pump() {
                    break;
                }
                continue;
            }
            if self.lens_clock_set() {
                // The overlay's lens has a moment coming: the wait ends at it, on time.
                let waiting = crate::turn_watch::wait_begins();
                let _ = self.wait_messages(INFINITE);
                crate::turn_watch::wait_ends(waiting);
                if !self.pump() {
                    break;
                }
                continue;
            }
            self.watch_work(Work::IDLE);
            let waiting = crate::turn_watch::wait_begins();
            // SAFETY: `msg` is a live local; the loop ends on WM_QUIT (0) or an error (-1).
            let got = unsafe { GetMessageW(&mut msg, None, 0, 0) };
            crate::turn_watch::wait_ends(waiting);
            if got.0 <= 0 {
                break;
            }
            self.handle_message(&msg);
        }
        self.shutdown();
    }

    /// Whether the overlay's lens clock is set ([`Overlay::lens_clock`]): a wait of the
    /// loop with nothing animating waits on it too ([`App::wait_messages`]).
    fn lens_clock_set(&self) -> bool {
        self.overlay
            .as_ref()
            .is_some_and(|o| o.lens_clock().is_some())
    }

    /// Waits up to `ms` (`INFINITE`: no limit) for a message, or for the overlay's lens
    /// clock while it is set; when the clock ends the wait, the lens's moment comes now
    /// ([`Overlay::on_lens_clock`]). What ended the wait.
    pub(super) fn wait_messages(&mut self, ms: u32) -> WAIT_EVENT {
        let clock = self.overlay.as_ref().and_then(Overlay::lens_clock);
        // SAFETY: the clock's handle is the overlay's, open while it lives, and nothing
        // runs during the wait to close it; with none, a plain wait for messages.
        let wait = unsafe {
            MsgWaitForMultipleObjectsEx(
                clock.as_ref().map(std::slice::from_ref),
                ms,
                QS_ALLINPUT,
                MWMO_INPUTAVAILABLE,
            )
        };
        if clock.is_some()
            && wait == WAIT_OBJECT_0
            && let Some(overlay) = self.overlay.as_mut()
        {
            overlay.on_lens_clock();
        }
        wait
    }

    /// Populates `waits` with the unique handles to wait on for the next animation frame of
    /// the overlay, the corner preview, the toast, the tray menu and the open editors; returns
    /// `false` when none moves. Reuses `waits`'s allocation across 240 Hz frames. Valid until
    /// the next message is handled.
    fn collect_frame_waits(&self, waits: &mut Vec<HANDLE>) -> bool {
        waits.clear();
        let mut active = self
            .overlay
            .as_ref()
            .is_some_and(|o| o.push_frame_waits(waits));
        let windows = [
            self.preview.as_ref().and_then(Preview::frame_waits),
            self.toast.as_ref().and_then(Toast::frame_waits),
            self.tray_menu
                .as_ref()
                .and_then(TrayMenuWindow::frame_waits),
            self.pin_menu.as_ref().and_then(|m| m.1.frame_waits()),
        ];
        let editors = self
            .editors
            .iter()
            .filter_map(Editor::frame_waits)
            .map(Some);
        for handle in windows.into_iter().flatten().chain(editors) {
            active = true;
            if let Some(h) = handle
                && !waits.contains(&h)
            {
                waits.push(h);
            }
        }
        active
    }

    /// One turn of the loop while the overlay, the preview or the toast animates: waits for
    /// a message or for one of `waits` (a display ready for the next frame), handles every
    /// waiting message first, then paints the frame. During a drag of the selection, a turn
    /// woken by a frame signal paints the overlay's frame first and handles the messages
    /// right after ([`paints_first`]). Input is never queued behind a frame for longer than
    /// one: at most one frame is painted between two looks at the queue, and none is waited
    /// for while input waits.
    /// `false` on WM_QUIT.
    fn animation_turn(&mut self, waits: &[HANDLE]) -> bool {
        let limit_ms = if self.reading.is_some() || !self.pin_flattens.is_empty() {
            1
        } else {
            FRAME_WAIT_LIMIT_MS
        };
        let waiting = crate::turn_watch::wait_begins();
        // SAFETY: `waits` are handles owned by the overlay's, the preview's and the toast's
        // targets; no message was handled since `frame_waits` gave them, so none was closed.
        let wait = unsafe {
            MsgWaitForMultipleObjectsEx(Some(waits), limit_ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
        };
        crate::turn_watch::wait_ends(waiting);
        let woke = Instant::now();
        let woke_qpc = (frame_trace::on() || frame_trace::editor_on()).then(vblank_guard::qpc_now);
        let signalled = wait
            .0
            .checked_sub(WAIT_OBJECT_0.0)
            .and_then(|i| waits.get(i as usize))
            .copied();
        let messages_only = wait.0 == WAIT_OBJECT_0.0 + waits.len() as u32;
        let first = paints_first(
            signalled.is_some(),
            self.overlay
                .as_ref()
                .is_some_and(|o| o.catches_up() || o.watching() || o.entrance_paints_first()),
        );
        if first && let Some(overlay) = self.overlay.as_mut() {
            let turn = FrameTurn {
                woke,
                woke_qpc,
                messages: 0,
                handling: Duration::ZERO,
            };
            overlay.on_frame_timed(signalled, turn);
        }
        let mut msg = MSG::default();
        let mut messages = 0u32;
        let mut needs_drain = false;
        // SAFETY: `msg` is a live local; messages of this thread only.
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            if msg.message == WM_QUIT {
                return false;
            }
            self.dispatch_message(&msg);
            if is_high_freq_pointer_msg(msg.message) {
                needs_drain = true;
            } else {
                self.drain();
                needs_drain = false;
            }
            messages = messages.saturating_add(1);
        }
        if needs_drain {
            self.drain();
        }
        let handling = woke.elapsed();
        if messages_only || self.quit {
            return !self.quit;
        }
        // A display is ready (`signalled`), or none signalled within the limit (WAIT_TIMEOUT
        // or WAIT_FAILED, and `signalled` is `None`).
        if !first && let Some(overlay) = self.overlay.as_mut() {
            let turn = FrameTurn {
                woke,
                woke_qpc,
                messages,
                handling,
            };
            overlay.on_frame_timed(signalled, turn);
        }
        if let Some(preview) = &self.preview {
            let renderer = self.overlay.as_ref().map(Overlay::renderer);
            if preview.on_frame(signalled, renderer.as_deref()) {
                // Invalidate the failure card before processing its close callback.
                drop(renderer);
                self.defer_failure_card();
            }
        }
        if let Some(toast) = self.toast.as_mut() {
            if toast.on_frame(signalled) {
                log_entrance_frames("toast", toast.entrance_frames());
            }
            if !toast.is_open() {
                self.toast_ended();
            }
        }
        if let Some(menu) = &self.tray_menu {
            menu.on_frame(signalled);
            if !menu.is_open() {
                self.tray_menu = None;
            }
        }
        if let Some((_, menu)) = &self.pin_menu {
            menu.on_frame(signalled);
            if !menu.is_open() {
                self.pin_menu = None;
            }
        }
        for editor in &self.editors {
            editor.on_frame_timed(signalled, woke, woke_qpc);
        }
        self.drain();
        true
    }

    pub(super) fn toast_ended(&mut self) {
        let failed = self.toast.take().is_some_and(|toast| !toast.presented());
        self.waiting.finish_warning(failed);
    }

    /// Handles every message and event already waiting, without blocking. `false` on
    /// WM_QUIT.
    pub(super) fn pump(&mut self) -> bool {
        let mut msg = MSG::default();
        // SAFETY: `msg` is a live local; messages of this thread only.
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            if msg.message == WM_QUIT {
                return false;
            }
            self.dispatch_message(&msg);
            if !is_high_freq_pointer_msg(msg.message) {
                self.drain();
            }
        }
        self.drain();
        true
    }

    /// Handles every message and event already waiting, without blocking; for tests.
    pub fn run_pending(&mut self) {
        let mut msg = MSG::default();
        // SAFETY: `msg` is a live local; messages of this thread only.
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            self.handle_message(&msg);
        }
        self.drain();
        self.poll_reading(false);
        self.poll_pin_flattens();
        // The settings remembered so far are on disk.
        self.settings_writer.flush();
    }

    /// Hands the keys back, finishes the saves under way and renders the clipboard's delayed
    /// formats. Windows settings stay as they are. Runs once; dropping the App runs it too.
    pub fn shutdown(&mut self) {
        // Give every shortcut back before waiting for a recording or a save.
        self.keys = Keys::default();
        self.mailbox.watch.stop();
        // A recording under way is finished and kept (at most a few seconds' wait).
        self.recorder.finish_for_quit();
        self.sync_display_hold();
        let unsaved = self.unsaved_editors();
        if unsaved > 0 {
            // `snip quit` and the session's end ask first; only a forced end (or a quit
            // without the message loop) gets here with edits unsaved.
            warn!(unsaved, "editor: closed with unsaved changes as Core ends");
        }
        self.editors.clear();
        // Pins do not survive Core.
        self.pin_flattens.clear();
        self.pins.drop_all();
        // A tool chosen in the last moments is not lost.
        if self.tool_due.is_some() || self.frame_memory.dirty {
            self.stop_tool_timer();
            self.write_last_tool();
        }
        // The choices remembered last are on disk before Core ends.
        self.settings_writer.flush();
        self.preview = None;
        self.toast = None;
        // A confirmed file copy may still be reading back before it has a job.
        if self
            .reading
            .as_ref()
            .is_some_and(|r| r.output == CaptureOutput::PngFile)
        {
            self.poll_reading(true);
        }
        self.png_copies.finish();
        self.reading = None;
        self.stage = Stage::Idle;
        self.waiting = Waiting::default();
        // Destroys their windows.
        self.tray_menu = None;
        self.pin_menu = None;
        self.pin_menu_slot.borrow_mut().take();
        self.toast_slot.borrow_mut().take();
        self.card_slot.borrow_mut().take();
        self.tray_menu_slot.borrow_mut().take();
        crate::tray_menu::drop_icons();
        self.drop_warm(DropReason::Unused);
        self.watcher = None;
        self.tray = None;
        // Saves already asked for finish first.
        self.saver = None;
        NOTICE_GATE.set(None);
        self.system.borrow_mut().exit(None);
        SYSTEM.set(None);
        MAILBOX.set(None);
        SETTINGS_FLUSH.set(None);
    }

    /// Only a capture needs watching between messages. A blocked overlay should
    /// clear quickly, unless restarting could discard an editor's work or a pin.
    pub(super) fn watch_work(&self, mut work: Work) {
        let capture = self.capture_open();
        if work == Work::IDLE && capture {
            work = Work::CAPTURE;
        }
        let protect_editor = if capture {
            self.editors.iter().any(Editor::blocks_update)
        } else {
            !self.editors.is_empty()
        };
        if self.pins.count() != 0 || protect_editor || !self.waiting.recovery.pending.is_empty() {
            work = work.with_picture();
        }
        self.mailbox.watch.working(work);
    }

    pub(super) fn dispatch_message(&mut self, msg: &MSG) {
        self.watch_work(Work::MESSAGE);
        let ours = msg.hwnd == self.hwnd;
        let wake = ours && msg.message == WM_SNIP_WAKE;
        self.woken |= wake;
        if ours && msg.message == WM_TIMER && msg.wParam.0 == WARM_TIMER {
            self.on_warm_timer();
        } else if ours && msg.message == WM_TIMER && msg.wParam.0 == LAYOUT_TIMER {
            self.on_layout_timer();
        } else if ours && msg.message == WM_TIMER && msg.wParam.0 == TOOL_TIMER {
            self.on_tool_timer();
        } else if ours && msg.message == WM_TIMER && msg.wParam.0 == IDLE_TRIM_TIMER {
            self.on_idle_trim_timer();
        } else if ours && msg.message == WM_TIMER && msg.wParam.0 == DRIVER_TRIM_TIMER {
            self.on_driver_trim_timer();
        } else if ours && msg.message == WM_TIMER && msg.wParam.0 == SWEEP_TIMER {
            crate::record_flow::sweep_temporary_soon(&self.data_dir);
        } else if ours && msg.message == WM_TIMER && msg.wParam.0 == SESSION_TIMER {
            self.watch_the_session();
        } else if ours && msg.message == WM_TIMER && msg.wParam.0 == SAVE_QUESTION_TIMER {
            self.kill_timer(SAVE_QUESTION_TIMER);
            // Even an early tick must end the wait once its only wake is gone.
            if let Some(round) = &mut self.unsaved_round {
                round.save_deadline = Some(Instant::now());
            }
        } else if ours && msg.message == WM_TIMER && msg.wParam.0 == SETTINGS_TIMER {
            self.on_settings_timer();
        } else if !wake {
            // SAFETY: `msg` came from GetMessageW or PeekMessageW on this thread.
            unsafe {
                let _ = TranslateMessage(msg);
                DispatchMessageW(msg);
            }
        }
    }

    pub(super) fn handle_message(&mut self, msg: &MSG) {
        self.dispatch_message(msg);
        self.drain();
    }

    /// Takes the overlay's result, then every waiting event, then applies settings that
    /// waited for the capture's end, then serves what the editor windows ask for.
    fn drain(&mut self) {
        let draining = crate::turn_watch::wait_begins();
        self.drain_events();
        crate::turn_watch::drain_ends(draining);
    }

    /// [`App::drain`]'s work.
    fn drain_events(&mut self) {
        loop {
            if self.update_quit {
                return;
            }
            if let Some((result, source)) = self.overlay.as_mut().and_then(Overlay::take_delivery) {
                self.watch_work(Work::CAPTURE);
                self.sync_key_routing();
                self.finish_capture(result, source);
                continue;
            }
            self.watch_work(Work::DRAIN);
            match self.events.try_recv() {
                Ok(event) => self.handle_event(event),
                Err(_) => break,
            }
        }
        // After `finish_capture`, so the capture is delivered first: nothing more on its way
        // to the clipboard. Only a check when nothing waits.
        if self.deferred.is_some()
            && !self.capture_in_progress()
            && let Some(settings) = self.deferred.take()
        {
            self.apply(settings);
        }
        self.sync_key_routing();
        self.sync_display_hold();
        self.sync_record_ahead();
        self.serve_editors();
        self.serve_pins();
        self.follow_device();
        self.renew_retired_overlay();
        self.schedule_tool_write();
        self.cool_ui_after_menu();
        self.schedule_idle_trim();
    }
}
