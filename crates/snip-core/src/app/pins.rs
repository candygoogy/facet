//! Pins: making, menu, saving, editing, copying, sizes.

use super::*;

/// What the toast says when a pin's picture can't be dragged to another app.
const DRAG_FAILED: &str = "Couldn\u{2019}t drag that image";

/// A large pin can finish after the editor that requested it has closed.
#[derive(Clone)]
pub(super) struct PinEditor {
    pub(super) name: Option<Arc<str>>,
    pub(super) hwnd: isize,
    pub(super) opened_picture: bool,
}

/// What a flattening of an editor's picture for a pin is for ([`App::poll_pin_flattens`]).
pub(super) enum PinFlat {
    /// The pin's PNG, for its menu.
    Png(PinId),
    /// A picture too large for a pin's layer, scaled down and then pinned centred on
    /// `centre` ([`App::pin_large_from_editor`]); `editor` says so if still open.
    Large { editor: PinEditor, centre: Point },
}

/// A flattening for a pin on its way back from the graphics card ([`App::pin_flattens`]).
pub(super) struct PinWork {
    pub(super) what: PinFlat,
    pub(super) work: Flattening,
    /// For a large pin read back in one strip, the crop to fill around it.
    strip: Option<PinStrip>,
    /// The bands back at the last look ([`Flattening::arrived`]).
    arrived: usize,
    /// When the card last gave something back: a band, or at first the start.
    pub(super) since: Instant,
}

impl PinWork {
    pub(super) fn new(what: PinFlat, work: Flattening) -> PinWork {
        PinWork {
            what,
            work,
            strip: None,
            arrived: 0,
            since: Instant::now(),
        }
    }

    /// Whether the card has given nothing back for [`READ_LIMIT`] at `now`. A picture made in
    /// bands may take longer than that in all: each band that comes starts the time again.
    fn stuck(&mut self, now: Instant) -> bool {
        let arrived = self.work.arrived();
        if arrived != self.arrived {
            self.arrived = arrived;
            self.since = now;
        }
        now.saturating_duration_since(self.since) >= READ_LIMIT
    }

    /// The picture if it is back, without waiting, unless the card is stuck: then waiting,
    /// for a picture made in bands only for its next one.
    fn take(&mut self, now: Instant) -> Result<Option<Bitmap>, WinError> {
        if self.stuck(now) {
            self.work.wait_next()
        } else {
            self.work.poll()
        }
    }
}

struct PinStrip {
    original: Arc<Bitmap>,
    crop: Rect,
    area: Rect,
}

/// The picture [`App::fit_large_pin`] scales down.
enum LargePin {
    /// Flattened with its drawing.
    Flat(Bitmap),
    /// The editor's own copy, with no drawing: read, not taken.
    Original(Arc<Bitmap>),
    /// A crop alone, or with one band of changed rows.
    Crop {
        original: Arc<Bitmap>,
        bounds: Rect,
        rows: Option<(Rect, Bitmap)>,
    },
}

impl App {
    /// How many pictures are pinned to the screen (the tray menu's "Close all pins (N)").
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "used only by this crate's tests")
    )]
    pub(crate) fn pin_count(&self) -> usize {
        self.pins.count()
    }

    /// Closes every pin, each fading out (the tray menu's and the pin menu's "Close all
    /// pins").
    pub(crate) fn close_all_pins(&mut self) {
        self.pins.close_all();
    }

    /// Hides every pin (the tray menu's "Hide pins", the pin menu's "Hide all pins"): each
    /// fades out, keeping its place, until [`App::show_pins`] or a new pin. A pin's menu
    /// leaves with them.
    pub(crate) fn hide_pins(&mut self) {
        if let Some((_, menu)) = &self.pin_menu {
            menu.leave();
        }
        self.pins.hide_all();
    }

    /// Shows the hidden pins again where they were (the tray menu's "Show pins (N)").
    pub(crate) fn show_pins(&mut self) {
        self.pins.show_all();
    }

    /// Brings back the last pin closed (the pin menu's and the tray menu's "Restore closed
    /// pin", Ctrl+Shift+T on a pin): its PNG decoded off this thread, then shown where it
    /// was, at its zoom and opacity, with a new pin's motion. Once: it is taken now.
    pub(crate) fn restore_pin(&mut self) {
        let Some(closed) = self.pins.take_closed() else {
            return;
        };
        let png = Arc::clone(&closed.png);
        self.decode_pin(png, move |app, bitmap| {
            let Some(renderer) = app.renderer.clone() else {
                return;
            };
            if let Err(e) = app.pins.restore(&renderer, &bitmap, closed) {
                warn!("pin: cannot bring it back: {e}");
            }
        });
    }

    /// "Pin from clipboard" (Home's New options, the tray menu, its key): the picture on the
    /// clipboard, read and decoded off this thread ([`snip_output::clipboard::paste_result`]), then
    /// pinned ([`App::on_clipboard_picture`]). False, and nothing done, while Pin to screen
    /// is off.
    pub(crate) fn pin_clipboard(&mut self) -> bool {
        if !self.settings.screenshots.pins {
            return false;
        }
        let spawned = self.spawn_picture(
            "snip-pin-paste",
            || {
                let started = Instant::now();
                use snip_output::clipboard::{PasteFailure, paste_result};
                match paste_result() {
                    Ok((b, format)) => {
                        info!(
                            format,
                            w = b.size.w,
                            h = b.size.h,
                            ms = ms_since(started),
                            "pin: clipboard picture read"
                        );
                        Ok(fit_bitmap_side(b))
                    }
                    Err(PasteFailure::Empty) => {
                        info!(ms = ms_since(started), "pin: no picture on the clipboard");
                        Err(PasteFailure::Empty)
                    }
                    Err(result) => {
                        warn!(
                            ?result,
                            ms = ms_since(started),
                            "pin: clipboard read failed"
                        );
                        Err(result)
                    }
                }
            },
            Self::on_clipboard_picture,
        );
        if let Err(e) = spawned {
            warn!("pin: cannot read the clipboard: {e}");
        }
        true
    }

    /// The clipboard's picture, read for "Pin from clipboard": pinned centred on the work
    /// area of the monitor under the pointer, at 100 % or zoomed out to fit 80 % of it, with
    /// a new pin's motion and the "Pinned to screen" toast; its PNG is made on a worker
    /// thread for its menu. No picture there: the toast says so, on that monitor.
    fn on_clipboard_picture(
        &mut self,
        picture: Result<Bitmap, snip_output::clipboard::PasteFailure>,
    ) {
        if !self.settings.screenshots.pins {
            info!("pin: disabled before paste completed");
            return;
        }
        let pointer = snip_win::cursor_state()
            .map(|c| Point { x: c.x, y: c.y })
            .unwrap_or(Point { x: 0, y: 0 });
        let (monitor, scale_percent) = pin_monitor(pointer);
        let bitmap = match picture {
            Ok(bitmap) => bitmap,
            Err(failure) => {
                self.show_toast(monitor, clipboard_paste_toast(failure));
                return;
            }
        };
        let Some(renderer) = self.renderer.clone() else {
            return;
        };
        let work = pin_work_area(monitor);
        let (at, zoom) = clipboard_pin_place(bitmap.size, work, scale_percent);
        let id = match self.pins.pin_bitmap_zoomed(&renderer, &bitmap, at, zoom) {
            Ok(id) => id,
            Err(e) => {
                error!("pin: cannot pin the clipboard's picture: {e}");
                return;
            }
        };
        self.pins.set_opened_picture(id, true);
        info!(pin = id.0, zoom, "pin: pinned from the clipboard");
        if let Some(area) = self.pins.rect(id) {
            self.say_pinned(area);
        }
        self.encode_pin_png(id, Arc::new(bitmap));
    }

    /// Pins the capture of `region`, Quick markup's `drawing` painted in: the pin shows at
    /// once in the selection's place, its picture copied on the graphics card from the
    /// frozen monitors, on top of every topmost window, over the overlay's closing windows: the
    /// same pixels as their frozen picture there (and the drawing, which fades out with
    /// their marks), so what is seen is the pin landing, its ring settling, its shadow
    /// rising and its badge coming, while the dim fades out round it. Under them, their
    /// picture hid all of that until they hid. The picture is then read back
    /// as a capture's is, off the UI thread's path, for auto-save and the pin's PNG; nothing
    /// reaches the clipboard and no sound or card follows: the pin is the confirmation, and
    /// once the picture is back the toast says "Pinned to screen" ([`App::say_pinned`]).
    pub(super) fn pin_capture(
        &mut self,
        region: Region,
        drawing: Option<Document>,
        mut source: CaptureSource,
        skip_hidden_scan: bool,
    ) {
        let started = Instant::now();
        let frozen = &mut source.frozen;
        // The pin and its saved picture need the same final pixels.
        let bounds = region.bounds();
        if frozen.clean_pending() {
            frozen.settle_for_output(bounds);
        }
        let pinned = match self.overlay.as_ref() {
            Some(overlay) => {
                let renderer = overlay.renderer();
                frozen_images(&renderer, frozen, bounds, false).and_then(|images| {
                    let parts: Vec<_> = images.iter().map(|(image, at)| (image, *at)).collect();
                    self.pins
                        .pin(&renderer, &parts, drawing.as_ref(), &region, &[])
                })
            }
            None => Err(WinError::new(
                "pin: no renderer",
                windows::Win32::Foundation::E_FAIL.0,
            )),
        };
        match pinned {
            Ok(pin) => {
                let ms = ms_since(started);
                info!(pin = pin.0, ms, "capture: pinned");
                self.pin_delivery = Some(pin);
                self.deliver(
                    region,
                    drawing,
                    CaptureOutput::Image,
                    source,
                    false,
                    skip_hidden_scan,
                );
                self.pin_delivery = None;
            }
            Err(e) => error!("capture: cannot pin the selection: {e}"),
        }
    }

    /// The picture of pinned capture `r` is back: saved as auto-save says (as any capture
    /// is), then encoded as the pin's PNG on a worker thread. The last capture, its card and
    /// the clipboard are left as they are.
    pub(super) fn on_pin_read(&mut self, r: &Reading, pin: PinId, bitmap: Bitmap) {
        let id = r.id;
        self.pins.track_capture(pin, id);
        if self.stage == Stage::Reading(id) {
            self.stage = Stage::Idle;
        }
        if self
            .waiting
            .timing
            .as_ref()
            .is_some_and(|d| d.capture == id)
        {
            self.waiting.timing = None;
        }
        let bitmap = Arc::new(bitmap);
        let plan = file_plan(false, self.settings.screenshots.auto_save, || {
            self.screenshots_folder()
        });
        // A PNG auto-save hands its bytes to the pin: no encode of its own.
        let mut png_from_save = false;
        if !matches!(plan, FilePlan::Nothing | FilePlan::AskWhere) {
            // Keep the write independent of the pin's lifetime. Closing a pin
            // also clears its pending PNG and can happen before the reply.
            let mut last = LastCapture::new(id, Arc::clone(&bitmap), false, true, true);
            last.parts = r.parts.clone();
            last.warning_area = Some(r.bounds);
            if let FilePlan::AutoInto(folder) = plan {
                let format = self.settings.screenshots.format;
                let name = file_name(Kind::Screenshot, local_now(), extension(format));
                let job = pinned_save_job(id, Arc::clone(&bitmap), folder, name, format, pin);
                let shares = job.pin.is_some();
                last.saving = self.send_save(job);
                png_from_save = last.saving && shares;
                if !last.saving {
                    last.save_failed =
                        Some((SaveFailure::Other, "the saving thread cannot start".into()));
                }
            } else if let FilePlan::Cannot(reason) = plan {
                last.save_failed = Some((SaveFailure::FolderMissing, reason));
            }
            if last.saving {
                self.waiting.earlier.push(last);
            } else {
                self.recover(last);
            }
        }
        // As Copy's toast, once the picture is back: never during the overlay's fade.
        if let Some(area) = self.pins.rect(pin) {
            self.say_pinned(area);
        }
        if !png_from_save {
            self.encode_pin_png(pin, bitmap);
        }
    }

    /// A pin was made at `area` from a capture: the top toast says "Pinned to screen" on its
    /// monitor, with the Pin glyph, when `copied_toast` is on (as Copy's toast).
    fn say_pinned(&mut self, area: Rect) {
        if self.settings.screenshots.copied_toast {
            self.show_toast(
                area,
                ToastSays::Say(
                    snip_render::ToastKind::Pinned,
                    snip_render::TOAST_TEXT_PINNED,
                ),
            );
        }
    }

    /// Settles the pins' closes and hands their events on; makes a new spare pin window
    /// once one was used, when the overlay does not need the UI thread.
    pub(super) fn serve_pins(&mut self) {
        // The overlay that holds the pins' chromes closed: they fade back in over its exit,
        // and are the pins' again once its windows are gone.
        if self.pins.is_covered() && !self.pins.lent_ahead() {
            let (open, fading) = self
                .overlay
                .as_ref()
                .map_or((false, false), |o| (o.is_open(), o.is_fading()));
            if fading {
                self.pins.reveal();
            } else if !open {
                self.pins.uncover();
            }
        }
        for event in self.pins.take_events() {
            self.on_pin_event(event);
        }
        // A pin could not show a change: if the device is lost, a new one is made here, and
        // `follow_device` (next in `drain`) makes every pin again, even when no other window
        // would have noticed.
        if self.pins.take_failed()
            && let Some(renderer) = self.renderer.clone()
        {
            self.mailbox.watch.working(Work::DEVICE);
            match renderer.recover_if_lost() {
                Ok(true) => info!("pin: the graphics device was lost and is made again"),
                Ok(false) => {}
                Err(e) => warn!("pin: cannot make the graphics device again: {e}"),
            }
        }
        // A pin that finished closing above may have parked its window.
        if !self.settings.screenshots.pins {
            self.pins.defer_spare();
        } else if self.pins.wants_spare()
            && let Some(o) = self
                .overlay
                .as_ref()
                .filter(|o| !o.is_open() && !o.is_fading())
        {
            let renderer = o.renderer();
            self.pins.prepare_spare(&renderer);
        }
    }

    /// What happened to a pin. The pin settles its own input (drag, zoom, opacity, close,
    /// its close button); its chrome comes with it, its label shows its zoom
    /// and opacity, and its menu and keys answer here.
    fn on_pin_event(&mut self, event: PinEvent) {
        debug!(?event, "pin");
        let renderer = self.renderer.clone();
        match event {
            PinEvent::HoverEnter(id) | PinEvent::DpiChanged { id, .. } => {
                // The count as the settings have it (the file may have been edited).
                self.pins
                    .set_hint_shown(self.settings.screenshots.pin_hint_shown);
                if let Some(r) = &renderer {
                    self.pins.show_chrome(r, id);
                }
            }
            PinEvent::LookChanged => {
                if let Some(r) = &renderer {
                    self.pins.refresh_look(r);
                }
            }
            PinEvent::Hint { id, at } => {
                if self.pin_menu.is_none()
                    && let Some(r) = &renderer
                    && let Some(times) = self.pins.show_hint(r, id, at)
                {
                    self.remember_pin_hint(times);
                }
            }
            PinEvent::ThroughTip { id, at } => {
                if self.pin_menu.is_none()
                    && let Some(r) = &renderer
                {
                    self.pins.show_through_tip(r, id, at);
                }
            }
            PinEvent::Zoomed { id, zoom, .. } => {
                // Zooming is what the hint teaches: it shows no more.
                if self.pins.hint_done() {
                    self.remember_pin_hint(crate::pin::PIN_HINT_TIMES);
                }
                if let Some(r) = &renderer {
                    let percent = (zoom * 100.0).round() as u32;
                    self.pins.show_label(r, id, &format!("{percent}%"));
                }
            }
            PinEvent::Opacity { id, percent } => {
                if let Some(r) = &renderer {
                    self.pins.show_label(r, id, &format!("Opacity {percent}%"));
                }
            }
            PinEvent::ContextMenu { id, at } => self.open_pin_menu(id, at),
            PinEvent::DragOut { id, at } => self.pin_request(id, PinRequest::DragOut(at)),
            PinEvent::Key {
                id,
                vk,
                ctrl,
                shift,
            } => {
                if let Some(action) = pin_key(vk, ctrl, shift) {
                    self.on_pin_action(id, action);
                }
            }
            PinEvent::Closing(id) => {
                // Its menu leaves as the pin fades (the frame loop drops it once gone).
                if let Some((menu_id, menu)) = &self.pin_menu
                    && *menu_id == id
                {
                    menu.leave();
                }
            }
            PinEvent::HoverLeave(_)
            | PinEvent::Focus { .. }
            | PinEvent::Moved { .. }
            | PinEvent::ClickThrough { .. } => {}
            // Pins can outlive an idle trim. Their surfaces have just
            // been released, so give the driver another idle period.
            PinEvent::Closed(id) => {
                self.waiting.recovery.masked.retain(|(pin, _)| *pin != id);
                self.idle_trim.mark_used();
            }
        }
    }

    /// Opens pin `id`'s menu at `at` (the pointer, or its corner from the keyboard).
    fn open_pin_menu(&mut self, id: PinId, at: Point) {
        // A menu still showing leaves under the new one ([`TrayMenuWindow::over`]).
        let old = self.pin_menu.take().map(|(_, menu)| menu);
        let Some(renderer) = self.renderer.clone() else {
            return;
        };
        let content = snip_render::TrayMenuContent {
            pin_opacity: Some(self.pins.opacity(id).unwrap_or(100)),
            restore: self.pins.can_restore(),
            ..Default::default()
        };
        let mb = self.mailbox.clone();
        let opened = TrayMenuWindow::open(
            &renderer,
            &self.pin_menu_slot,
            at,
            None,
            content,
            move |item, opacity| {
                if let Some(action) = pin_menu_action(item, opacity) {
                    mb.send(Event::Call(Box::new(move |app: &mut App| {
                        app.on_pin_action(id, action);
                    })));
                }
            },
        );
        match opened {
            Ok(menu) => {
                if let Some(old) = old {
                    menu.over(old);
                }
                self.pin_menu = Some((id, menu));
            }
            Err(e) => warn!("pin: cannot open its menu: {e}"),
        }
    }

    /// Does `action` to pin `id`, from its menu or its keys.
    fn on_pin_action(&mut self, id: PinId, action: PinAction) {
        match action {
            PinAction::Copy => {
                self.pin_request(id, PinRequest::Copy(snip_output::ClipTicket::now()));
            }
            PinAction::SaveAs => self.pin_request(id, PinRequest::SaveAs),
            PinAction::Edit => self.pin_request(id, PinRequest::Edit),
            PinAction::Zoom100 => self.pins.set_zoom(id, 1.0),
            PinAction::ZoomBy(n) => self.pins.zoom_by(id, n),
            PinAction::Opacity(percent) => self.pins.set_opacity(id, percent),
            PinAction::Close => self.pins.close(id),
            PinAction::CloseAll => self.close_all_pins(),
            PinAction::ClickThrough => self.pins.set_click_through(id, true),
            PinAction::Restore => self.restore_pin(),
            PinAction::HideAll => self.hide_pins(),
            PinAction::Menu => {
                if let Some(r) = self.pins.rect(id) {
                    self.open_pin_menu(
                        id,
                        Point {
                            x: r.left + 12,
                            y: r.top + 12,
                        },
                    );
                }
            }
        }
    }

    /// Copy, Save as or Open in editor for pin `id`: done now when its PNG is there, else
    /// kept until it comes ([`PinManager::wait_for_png`], [`App::encode_pin_png`]).
    pub(super) fn pin_request(&mut self, id: PinId, request: PinRequest) {
        let Some(area) = self.pins.rect(id) else {
            return;
        };
        let Some(png) = self.pins.png(id) else {
            if self.pins.wait_for_png(id, request) {
                info!(pin = id.0, "pin: waits for its picture");
            } else if self.pins.png_unavailable(id) {
                let problem = snip_render::ToastKind::Problem;
                match request {
                    PinRequest::Copy(_) => self.say_pin_copied(CopyEnd::Failed, area),
                    PinRequest::SaveAs => self.show_toast(
                        area,
                        ToastSays::Say(problem, crate::editor_window::SAVE_FAILED),
                    ),
                    PinRequest::Edit => self.show_toast(
                        area,
                        ToastSays::Say(problem, crate::open_picture::OPEN_BUSY),
                    ),
                    PinRequest::DragOut(_) if crate::win_input::main_button_held() => {
                        self.say_drag_failed(id);
                    }
                    PinRequest::DragOut(_) => {}
                }
            }
            return;
        };
        match request {
            PinRequest::Copy(ticket) => self.copy_pin(png, area, ticket),
            PinRequest::SaveAs => self.save_pin_as(id, png, area),
            PinRequest::Edit => self.edit_pin(id, png, area),
            PinRequest::DragOut(at) => self.drag_pin_out(id, png, at),
        }
    }

    /// Ctrl+drag on pin `id` passed its threshold, pressed `at` in its window: its PNG is
    /// written to the temporary folder (auto-save off's, whose files go after a day) and
    /// dragged out as that file and as a picture ([`snip_output::drag_out`]), the pin
    /// staying where it is. Only while the main button is still down: a drag that waited for
    /// the PNG past the release does nothing. A file not dropped anywhere is removed.
    fn drag_pin_out(&mut self, id: PinId, png: Arc<Vec<u8>>, at: Point) {
        // The button now, not as this thread's messages last saw it: the release may still
        // be queued behind the PNG's arrival.
        if !crate::win_input::main_button_held() {
            info!(
                pin = id.0,
                "pin: the drag out ended before its picture came"
            );
            return;
        }
        let started = Instant::now();
        let folder = snip_ipc::temporary_recordings_folder(&self.data_dir);
        let source = self.pins.transfer_name(id);
        let thumb = self.pins.thumb(id);
        let offset = match (thumb.as_deref(), self.pins.rect(id)) {
            (Some(t), Some(r)) => (
                at.x * t.size.w as i32 / (r.width() as i32).max(1),
                at.y * t.size.h as i32 / (r.height() as i32).max(1),
            ),
            _ => (0, 0),
        };
        match drag_png(&folder, source.as_deref(), png.as_slice(), |path| {
            info!(pin = id.0, ms = ms_since(started), "pin: dragged out");
            snip_output::drag_out(path, &png, thumb.as_deref(), offset)
        }) {
            Ok(Ok(true)) => info!(pin = id.0, "pin: dropped"),
            Ok(Ok(false)) => info!(pin = id.0, "pin: drag finished"),
            Ok(Err(e)) => {
                warn!("pin: cannot drag it out: {e}");
                self.say_drag_failed(id);
            }
            Err(e) => {
                warn!(kind=?e.kind(), "pin: cannot write its picture to drag it out");
                self.say_drag_failed(id);
            }
        }
    }

    /// Dragging pin `id` out to another app failed: the toast on its monitor says so.
    fn say_drag_failed(&mut self, id: PinId) {
        if let Some(area) = self.pins.rect(id) {
            let problem = snip_render::ToastKind::Problem;
            self.show_toast(area, ToastSays::Say(problem, DRAG_FAILED));
        }
    }

    /// "Copy", asked for at `ticket`: the pin's picture (its PNG, the pin at `area`) to the
    /// clipboard, decoded off this thread; then the toast confirms it
    /// ([`App::say_pin_copied`]).
    fn copy_pin(&mut self, png: Arc<Vec<u8>>, area: Rect, ticket: snip_output::ClipTicket) {
        let mb = self.mailbox.clone();
        let spawned = std::thread::Builder::new()
            .name("snip-pin-copy".into())
            .spawn(move || {
                let copied = CopyEnd::from(&snip_output::clipboard::copy_pin_png(png, ticket));
                mb.send(Event::Call(Box::new(move |app: &mut App| {
                    app.say_pin_copied(copied, area);
                })));
            });
        if let Err(e) = spawned {
            warn!("pin: cannot copy: {e}");
        }
    }

    /// A pin's picture went to the clipboard (`copied`) or could not, the pin at `area`: the
    /// top toast on its monitor says "Copied to clipboard" when the `copied_toast` setting is
    /// on, as a capture's copy does (a pin has no bar to say it under); a failure always
    /// says so, and a newer copy in its place nothing.
    pub(super) fn say_pin_copied(&mut self, copied: CopyEnd, area: Rect) {
        let says = match copied {
            CopyEnd::Copied if self.settings.screenshots.copied_toast => {
                ToastSays::Say(snip_render::ToastKind::Done, crate::record_flow::COPIED)
            }
            CopyEnd::Copied | CopyEnd::Newer => return,
            CopyEnd::Failed => copy_failed_toast(),
        };
        self.show_toast(area, says);
    }

    /// Decodes the pin's PNG on a worker thread, then hands the picture to `then` on this
    /// one.
    fn decode_pin(
        &self,
        png: Arc<Vec<u8>>,
        then: impl FnOnce(&mut App, Arc<Bitmap>) + Send + 'static,
    ) {
        let spawned = self.spawn_picture(
            "snip-pin-decode",
            move || snip_output::encode::decode_png(&png),
            move |app, bitmap| match bitmap {
                Some(bitmap) => then(app, Arc::new(bitmap)),
                None => warn!("pin: cannot read its picture back"),
            },
        );
        if let Err(e) = spawned {
            warn!("pin: cannot read its picture back: {e}");
        }
    }

    /// The pin owns its Save as dialog so the dialog stays above it.
    fn save_pin_as(&mut self, id: PinId, png: Arc<Vec<u8>>, area: Rect) {
        let owner = self.pins.hwnd(id).unwrap_or(0);
        let Some((path, format)) = self.choose_save_path(owner) else {
            return;
        };
        self.save_pin_to(id, png, path, format, area);
    }

    /// Queue the whole save now, including any decode. Session end waits for this
    /// worker and cannot dispatch another UI callback to start a write.
    pub(super) fn save_pin_to(
        &mut self,
        pin: PinId,
        png: Arc<Vec<u8>>,
        path: PathBuf,
        format: ImageFormat,
        area: Rect,
    ) {
        let capture = PIN_SAVE | self.next_pin_save;
        self.next_pin_save += 1;
        let id = self.pins.picture_id(pin);
        self.new_attempt(id);
        self.pin_saves
            .push((capture, Kept::pin(id, Arc::clone(&png), area)));
        let sent = self.send_save(SaveJob {
            capture,
            picture: SavePicture::Pin(png, format),
            target: SaveTarget::Exact(Replacement::checked(path)),
            pin: None,
        });
        if !sent {
            self.on_pin_saved(
                capture,
                SaveOutcome::NeedsOtherFolder {
                    reason: "the saving thread cannot start".to_owned(),
                    stage: snip_output::SaveStage::Queue,
                    code: None,
                    kind: SaveFailure::Other,
                },
            );
        }
    }

    pub(super) fn on_pin_saved(&mut self, capture: u64, outcome: SaveOutcome) {
        let Some(i) = self.pin_saves.iter().position(|save| save.0 == capture) else {
            return;
        };
        let (_, source) = self.pin_saves.swap_remove(i);
        match outcome {
            SaveOutcome::Saved(path) => {
                info!("pin: saved");
                self.resolve_capture(source.id, Instant::now(), Some(path));
            }
            SaveOutcome::NeedsOtherFolder { kind, .. } if source.saved.is_some() => {
                self.show_toast(
                    source.warning_area.unwrap_or_default(),
                    ToastSays::Say(
                        snip_render::ToastKind::Problem,
                        crate::editor_window::save_failed_text(kind),
                    ),
                );
            }
            SaveOutcome::NeedsOtherFolder {
                reason,
                kind,
                stage,
                ..
            } => {
                warn!(capture, ?stage, "pin: not saved");
                let note = PreviewNote::SaveFailed { reason, kind };
                if let Some(f) = self.waiting.recovery.get_mut(source.id) {
                    let changed = f.note != note;
                    f.note = note;
                    f.source.warning_area = source.warning_area;
                    if changed && matches!(f.offer, Offer::Card(_)) {
                        self.show_failure(source.id);
                    } else if !self.settings.screenshots.preview_errors {
                        f.warning = Some(Warning::Ready);
                    }
                } else {
                    self.recover_source(source, note, false);
                }
            }
        }
    }

    /// "Open in editor": the pin's picture in a new editor window, near the pin; the pin
    /// stays. The picture is decoded off this thread.
    fn edit_pin(&mut self, pin: PinId, png: Arc<Vec<u8>>, area: Rect) {
        let id = self.pins.picture_id(pin);
        let source = if self.pins.opened_picture(pin) {
            EditorSource::Artwork
        } else {
            EditorSource::Capture
        };
        let name = self.pins.transfer_name(pin);
        self.decode_pin(png, move |app, bitmap| {
            if let Err(e) = app.open_editor_while(bitmap, None, Some(area), source, name, &|| true)
            {
                warn!("pin: cannot open the editor: {e}");
            } else if let Some(editor) = app.editors.last() {
                editor.track_capture(id);
                app.retire_offer(id);
            }
        });
    }

    /// [`App::pin_from_editor`] of a picture longer than a pin's layer can be (one bitmap of
    /// the graphics card, [`MAX_BITMAP_SIDE`]) either way: flattened now, scaled down to fit
    /// as a clipboard picture is ([`fit_bitmap_side`], on a worker thread) and pinned as one,
    /// zoomed out to fit the work area, centred where the editor shows it.
    fn pin_large_from_editor(
        &mut self,
        editor: PinEditor,
        src: crate::PinSource,
        renderer: &Renderer,
    ) {
        let centre = Point {
            x: (src.shown.left + src.shown.right) / 2,
            y: (src.shown.top + src.shown.bottom) / 2,
        };
        match src.drawing.picture_change() {
            PictureChange::Original => {
                self.fit_large_pin(editor, centre, LargePin::Original(src.picture));
                return;
            }
            PictureChange::Crop => {
                self.fit_large_pin(
                    editor,
                    centre,
                    LargePin::Crop {
                        original: src.picture,
                        bounds: src.part,
                        rows: None,
                    },
                );
                return;
            }
            PictureChange::Paint => {}
        }
        let mut strip = None;
        let work = if let Some((area, work)) = snip_render::start_painted_strip(
            renderer,
            &src.picture,
            &src.image,
            &src.drawing,
            src.part,
        ) {
            strip = Some(PinStrip {
                original: src.picture,
                crop: src.part,
                area,
            });
            Ok(work)
        } else {
            // Paint and read back band by band on later turns.
            snip_render::start_flatten_image(
                renderer,
                &src.picture,
                &src.image,
                src.drawing,
                Point { x: 0, y: 0 },
                &Region::Rect(src.part),
                None,
            )
        };
        match work {
            Ok(mut work) => {
                work.wake_with(self.mailbox.waker());
                let mut pin = PinWork::new(PinFlat::Large { editor, centre }, work);
                pin.strip = strip;
                self.pin_flattens.push(pin);
                self.poll_pin_flattens();
            }
            Err(e) => self.editor_pin_failed(editor, &e),
        }
    }

    /// A picture asked for with "Pin to screen" in `editor` never became a pin: the editor's
    /// toast says so (if it is still open), as nothing else would show it.
    fn editor_pin_failed(&self, editor: PinEditor, why: &dyn std::fmt::Display) {
        error!("editor: cannot pin the picture: {why}");
        if let Some(e) = self.editors.iter().find(|e| e.hwnd() == editor.hwnd) {
            e.say_pin_failed();
        }
    }

    /// Scales a picture too large for a pin down to fit ([`fit_bitmap_side`], on a worker
    /// thread) and pins it ([`App::on_large_editor_pin`]).
    fn fit_large_pin(&mut self, editor: PinEditor, centre: Point, picture: LargePin) {
        let ready = editor.clone();
        let spawned = self.spawn_picture(
            "snip-pin-fit",
            move || {
                let started = Instant::now();
                let fitted = match picture {
                    LargePin::Flat(b) => fit_bitmap_side(b),
                    LargePin::Original(picture) => fit_bitmap_side_of(&picture),
                    LargePin::Crop {
                        original,
                        bounds,
                        rows,
                    } => {
                        let max = snip_geometry::Size {
                            w: MAX_BITMAP_SIDE,
                            h: MAX_BITMAP_SIDE,
                        };
                        let strip = rows.as_ref().map(|(area, pixels)| (*area, pixels));
                        let fitted =
                            snip_render::thumbnail_with_strip(&original, bounds, strip, max);
                        info!(
                            w = fitted.size.w,
                            h = fitted.size.h,
                            "pin: clipboard picture scaled down to fit the graphics card"
                        );
                        fitted
                    }
                };
                info!(
                    ms = ms_since(started),
                    "editor: large picture scaled down to pin"
                );
                fitted
            },
            move |app, fitted| app.on_large_editor_pin(ready, fitted, centre),
        );
        if let Err(e) = spawned {
            self.editor_pin_failed(editor, &e);
        }
    }

    /// The scaled-down picture of [`App::pin_large_from_editor`], pinned centred on
    /// `centre` (kept on its monitor's work area) at the zoom that fits it as a clipboard
    /// picture's; the editor (`editor`, if still open) says so.
    fn on_large_editor_pin(&mut self, editor: PinEditor, bitmap: Bitmap, centre: Point) {
        if !self.settings.screenshots.pins {
            // As the pins already open, which went with the setting: but not without a word.
            self.editor_pin_failed(editor, &"pins were turned off meanwhile");
            return;
        }
        let Some(renderer) = self.renderer.clone() else {
            self.editor_pin_failed(editor, &"renderer unavailable");
            return;
        };
        let (monitor, scale_percent) = pin_monitor(centre);
        let work = pin_work_area(monitor);
        let (placed, zoom) = clipboard_pin_place(bitmap.size, work, scale_percent);
        // Centred on the editor's view as far as the work area lets it, not the monitor's.
        let shown = snip_geometry::pin_size(bitmap.size, zoom);
        let (w, h) = (shown.w as i32, shown.h as i32);
        let keep = |c: i32, half: i32, lo: i32, hi: i32, fallback: i32| {
            if hi - lo < 2 * half {
                fallback
            } else {
                (c - half).clamp(lo, hi - 2 * half)
            }
        };
        let at = Point {
            x: keep(centre.x, w / 2, work.left, work.right, placed.x),
            y: keep(centre.y, h / 2, work.top, work.bottom, placed.y),
        };
        let id = match self.pins.pin_bitmap_zoomed(&renderer, &bitmap, at, zoom) {
            Ok(id) => id,
            Err(e) => {
                self.editor_pin_failed(editor, &e);
                return;
            }
        };
        self.pins.set_transfer_name(id, editor.name);
        self.pins.set_opened_picture(id, editor.opened_picture);
        info!(pin = id.0, zoom, "editor: pinned, scaled down");
        if self.settings.screenshots.copied_toast
            && let Some(e) = self.editors.iter().find(|e| e.hwnd() == editor.hwnd)
        {
            e.say_pinned();
        }
        self.encode_pin_png(id, Arc::new(bitmap));
    }

    /// The pin texture and its eventual drag-out PNG share the final bitmap.
    fn show_framed_pin(
        &mut self,
        editor: PinEditor,
        shown: Rect,
        fitted: bool,
        pixels: Option<Arc<Bitmap>>,
    ) {
        let Some(pixels) = pixels else {
            self.editor_pin_failed(editor, &"cannot compose frame");
            return;
        };
        let centre = Point {
            x: (shown.left + shown.right) / 2,
            y: (shown.top + shown.bottom) / 2,
        };
        if fitted {
            self.on_large_editor_pin(editor, Arc::unwrap_or_clone(pixels), centre);
            return;
        }
        if !self.settings.screenshots.pins {
            self.editor_pin_failed(editor, &"pins were turned off meanwhile");
            return;
        }
        let Some(renderer) = self.renderer.clone() else {
            self.editor_pin_failed(editor, &"renderer unavailable");
            return;
        };
        let size = pixels.size;
        let region = Region::Rect(Rect {
            left: 0,
            top: 0,
            right: size.w as i32,
            bottom: size.h as i32,
        });
        let at = Point {
            x: centre.x - size.w as i32 / 2,
            y: centre.y - size.h as i32 / 2,
        };
        let placed = renderer.image_of(&pixels).and_then(|image| {
            self.pins.pin_at(
                &renderer,
                &[(&image, Point { x: 0, y: 0 })],
                None,
                &region,
                at,
                Some(shown),
            )
        });
        let id = match placed {
            Ok(id) => id,
            Err(e) => {
                self.editor_pin_failed(editor, &e);
                return;
            }
        };
        self.pins.set_transfer_name(id, editor.name);
        self.pins.set_opened_picture(id, true);
        if self.settings.screenshots.copied_toast
            && let Some(e) = self.editors.iter().find(|e| e.hwnd() == editor.hwnd)
        {
            e.say_pinned();
        }
        self.encode_pin_png(id, pixels);
    }

    /// "Pin to screen" in editor `i` (its More menu, Ctrl+T): its picture as it is now,
    /// drawing and crop in, pinned at 100 % centred where the editor shows it, growing out
    /// of the editor's view; the editor stays. The PNG follows from a read-back.
    pub(super) fn pin_from_editor(&mut self, i: usize) {
        if !self.settings.screenshots.pins {
            return;
        }
        let Some(window) = self.editors.get(i) else {
            return;
        };
        let Some(renderer) = self.renderer.clone() else {
            window.say_pin_failed();
            return;
        };
        let Some(src) = dispatch_editor_pin(window, |input, shown, fitted| {
            let editor = PinEditor {
                name: window.transfer_name(),
                hwnd: window.hwnd(),
                opened_picture: true,
            };
            let ready = editor.clone();
            if let Err(e) = self.spawn_picture(
                "frame-pin",
                move || framed_pin_pixels(input, fitted),
                move |app, pixels| app.show_framed_pin(ready, shown, fitted, pixels),
            ) {
                self.editor_pin_failed(editor, &e);
            }
        }) else {
            return;
        };
        let editor = PinEditor {
            name: window.transfer_name(),
            hwnd: window.hwnd(),
            opened_picture: src.opened_picture,
        };
        let size = src.part.size();
        if size.w > MAX_BITMAP_SIDE || size.h > MAX_BITMAP_SIDE {
            self.pin_large_from_editor(editor, src, &renderer);
            return;
        }
        let at = Point {
            x: (src.shown.left + src.shown.right) / 2 - size.w as i32 / 2,
            y: (src.shown.top + src.shown.bottom) / 2 - size.h as i32 / 2,
        };
        let region = Region::Rect(src.part);
        let parts = [(&src.image, Point { x: 0, y: 0 })];
        let pinned = self.pins.pin_at(
            &renderer,
            &parts,
            Some(&src.drawing),
            &region,
            at,
            Some(src.shown),
        );
        let id = match pinned {
            Ok(id) => id,
            Err(e) => {
                self.editor_pin_failed(editor, &e);
                return;
            }
        };
        self.pins.set_transfer_name(id, editor.name);
        self.pins.set_opened_picture(id, editor.opened_picture);
        info!(pin = id.0, "editor: pinned");
        // The editor stays: its own toast under its command row says it, as its Copy does.
        if self.settings.screenshots.copied_toast {
            window.say_pinned();
        }
        if crate::editor_window::uses_original_pixels(&src.drawing) {
            if let Some(capture) = window.capture_id() {
                self.pins.track_capture(id, capture);
            }
            self.encode_pin_png(id, src.picture);
            return;
        }
        // The PNG's pixels come back from the graphics card on a later turn, never waited
        // for here ([`App::poll_pin_flattens`]).
        match snip_render::start_flatten_image(
            &renderer,
            &src.picture,
            &src.image,
            &src.drawing,
            Point { x: 0, y: 0 },
            &region,
            None,
        ) {
            Ok(work) => {
                self.pin_flattens.push(PinWork::new(PinFlat::Png(id), work));
                self.poll_pin_flattens();
            }
            Err(e) => {
                warn!("pin: no PNG for its menu: {e}");
                self.pin_png_failed(id);
            }
        }
    }

    /// Takes the editors' pinned pictures that are back from the graphics card, without
    /// waiting (waiting once the card is stuck: [`PinWork::take`]), and encodes each as its
    /// pin's PNG.
    pub(super) fn poll_pin_flattens(&mut self) {
        self.poll_pin_flattens_at(Instant::now());
    }

    pub(super) fn poll_pin_flattens_at(&mut self, now: Instant) {
        let mut i = 0;
        while let Some(pin) = self.pin_flattens.get_mut(i) {
            let result = match pin.take(now) {
                Ok(None) => {
                    i += 1;
                    continue;
                }
                Ok(Some(bitmap)) => Ok(bitmap),
                Err(e) => Err(e),
            };
            let pin = self.pin_flattens.swap_remove(i);
            match (result, pin.what) {
                (Ok(bitmap), PinFlat::Png(id)) => {
                    self.encode_pin_png(id, Arc::new(bitmap));
                }
                (Ok(bitmap), PinFlat::Large { editor, centre }) => {
                    let picture = match pin.strip {
                        Some(strip) => LargePin::Crop {
                            original: strip.original,
                            bounds: strip.crop,
                            rows: Some((strip.area, bitmap)),
                        },
                        None => LargePin::Flat(bitmap),
                    };
                    self.fit_large_pin(editor, centre, picture);
                }
                (Err(e), PinFlat::Png(id)) => {
                    warn!(pin = id.0, "pin: no PNG for its menu: {e}");
                    self.pin_png_failed(id);
                }
                (Err(e), PinFlat::Large { editor, .. }) => {
                    self.editor_pin_failed(editor, &e);
                }
            }
        }
    }

    /// Encodes the pin's PNG on a worker thread, for its menu's actions, and its drag image.
    fn encode_pin_png(&mut self, pin: PinId, bitmap: Arc<Bitmap>) {
        let mb = self.mailbox.clone();
        let spawned = std::thread::Builder::new()
            .name("snip-pin-png".into())
            .spawn(move || {
                let png = Arc::new(snip_output::encode_png(&bitmap));
                // Its drag image, here too: a drag out only writes the file.
                let thumb = snip_output::drag_thumbnail(&bitmap);
                mb.send(Event::Call(Box::new(move |app: &mut App| {
                    app.pin_png_made(pin, png, thumb);
                })));
            });
        if let Err(e) = spawned {
            warn!("pin: cannot encode its picture: {e}");
            self.pin_png_failed(pin);
        }
    }

    /// The visible pin stays, but no menu action can wait for this read or encode.
    pub(super) fn pin_png_failed(&mut self, pin: PinId) {
        if let Some(request) = self.pins.fail_png(pin) {
            self.pin_request(pin, request);
        }
    }

    /// The pin's PNG and drag image are made (by its own encode, or by the auto-save of
    /// its capture): what was asked of the pin while it waited is done now.
    pub(super) fn pin_png_made(&mut self, pin: PinId, png: Arc<Vec<u8>>, thumb: Bitmap) {
        if png.is_empty() {
            self.pin_png_failed(pin);
            return;
        }
        self.pins.set_thumb(pin, thumb);
        if let Some(request) = self.pins.set_png(pin, png) {
            self.pin_request(pin, request);
        }
    }
}

/// Direct2D's largest bitmap side on feature level 10 and up.
const MAX_BITMAP_SIDE: u32 = 16_384;

/// Send prepared output to the worker. Only ordinary pictures can go directly
/// to the pin manager with their original image and drawing.
pub(crate) fn dispatch_editor_pin(
    window: &Editor,
    submit: impl FnOnce(SaveInput, Rect, bool),
) -> Option<crate::PinSource> {
    let Some(src) = window.pin_source() else {
        window.say_pin_failed();
        return None;
    };
    let Some(input) = src.framed else {
        return Some(src);
    };
    // Spotlight and cached frames already have their final pixels. Only a
    // frame still awaiting composition needs a layout to determine its size.
    let size = match &input {
        SaveInput::Ready(pixels) => Some(pixels.size),
        SaveInput::Framed(_) => src.drawing.frame_layout().map(|layout| layout.size()),
        SaveInput::Rows(_) => None,
    };
    let Some(size) = size else {
        window.say_pin_failed();
        return None;
    };
    submit(input, src.shown, size.w.max(size.h) > MAX_BITMAP_SIDE);
    None
}

pub(crate) fn framed_pin_pixels(input: SaveInput, fitted: bool) -> Option<Arc<Bitmap>> {
    match input {
        SaveInput::Framed(plan) => plan.pin(MAX_BITMAP_SIDE),
        SaveInput::Ready(pixels) if fitted => Some(Arc::new(fit_bitmap_side_of(&pixels))),
        SaveInput::Ready(pixels) => Some(pixels),
        SaveInput::Rows(_) => None,
    }
}

/// `b`, scaled down to fit [`MAX_BITMAP_SIDE`] each way (keeping its shape) when it is
/// larger, so the graphics card can hold it: a clipboard picture may be any size. Slow on
/// such a picture: call it off the UI thread.
pub(super) fn fit_bitmap_side(b: Bitmap) -> Bitmap {
    if b.size.w <= MAX_BITMAP_SIDE && b.size.h <= MAX_BITMAP_SIDE {
        return b;
    }
    let fitted = fit_bitmap_side_of(&b);
    info!(
        w = fitted.size.w,
        h = fitted.size.h,
        "pin: clipboard picture scaled down to fit the graphics card"
    );
    fitted
}

/// [`fit_bitmap_side`] of a picture shared with its owner: scaled down when it is larger,
/// else copied. Slow on such a picture: call it off the UI thread.
pub(super) fn fit_bitmap_side_of(b: &Bitmap) -> Bitmap {
    if b.size.w <= MAX_BITMAP_SIDE && b.size.h <= MAX_BITMAP_SIDE {
        return b.clone();
    }
    let max = snip_geometry::Size {
        w: MAX_BITMAP_SIDE,
        h: MAX_BITMAP_SIDE,
    };
    snip_render::thumbnail(b, max)
}

fn pin_monitor(pointer: Point) -> (Rect, u32) {
    snip_win::monitors()
        .ok()
        .map(|l| {
            let m = l.nearest(pointer);
            (m.bounds, m.scale_percent)
        })
        .unwrap_or((
            Rect {
                left: pointer.x,
                top: pointer.y,
                right: pointer.x + 1,
                bottom: pointer.y + 1,
            },
            100,
        ))
}

fn pin_work_area(monitor: Rect) -> Rect {
    snip_render::window::transient::work_area_for(monitor)
        .ok()
        .and_then(|(work, _)| work.intersect(&monitor))
        .unwrap_or(monitor)
}

/// How much of a monitor's work area a picture pinned from the clipboard may take, each way.
const CLIPBOARD_PIN_FIT: f64 = 0.8;

/// Where a picture of `size` pixels pinned from the clipboard goes on a monitor with work
/// area `work` at `scale_percent`: its window's top-left corner, centred, and its zoom, 1.0
/// (100 %) or less so it fits [`CLIPBOARD_PIN_FIT`] of the work area each way, never under
/// the picture's least ([`snip_geometry::pin_min_zoom`]), which the wheel keeps too.
fn clipboard_pin_place(size: snip_geometry::Size, work: Rect, scale_percent: u32) -> (Point, f32) {
    let room =
        |work: u32, picture: u32| CLIPBOARD_PIN_FIT * f64::from(work) / f64::from(picture.max(1));
    let fit = room(work.width(), size.w).min(room(work.height(), size.h));
    let least = snip_geometry::pin_min_zoom(size, scale_percent);
    let zoom = (fit.min(1.0) as f32).max(least);
    let shown = snip_geometry::pin_size(size, zoom);
    let at = Point {
        x: work.left + (work.width() as i32 - shown.w as i32) / 2,
        y: work.top + (work.height() as i32 - shown.h as i32) / 2,
    };
    (at, zoom)
}

/// The bit that marks a pin's "Save as" job on the saving thread: no capture's number
/// has it ([`App::save_pin_to`]).
pub(super) const PIN_SAVE: u64 = 1 << 63;

fn clipboard_paste_toast(failure: snip_output::clipboard::PasteFailure) -> ToastSays {
    use snip_ipc::OpenFailure;
    use snip_output::clipboard::PasteFailure;
    use snip_render::{TOAST_TEXT_NO_PICTURE, ToastKind};
    match failure {
        PasteFailure::Empty => ToastSays::Say(ToastKind::Note, TOAST_TEXT_NO_PICTURE),
        PasteFailure::Busy | PasteFailure::Read => ToastSays::Say(
            ToastKind::Problem,
            crate::open_picture::open_error_toast(OpenFailure::Unavailable),
        ),
        PasteFailure::Invalid => {
            ToastSays::Say(ToastKind::Problem, crate::editor_window::PIN_FAILED)
        }
        PasteFailure::Changed => ToastSays::Say(
            ToastKind::Problem,
            crate::open_picture::open_error_toast(OpenFailure::ClipboardChanged),
        ),
    }
}

#[test]
fn pin_from_clipboard_reports_read_failures_as_problems() {
    use snip_output::clipboard::PasteFailure;
    use snip_render::{TOAST_TEXT_NO_PICTURE, ToastKind};
    for failure in [
        PasteFailure::Empty,
        PasteFailure::Busy,
        PasteFailure::Read,
        PasteFailure::Invalid,
    ] {
        let got = clipboard_paste_toast(failure);
        if failure == PasteFailure::Empty {
            assert_eq!(got, ToastSays::Say(ToastKind::Note, TOAST_TEXT_NO_PICTURE));
        } else {
            assert!(
                matches!(got, ToastSays::Say(ToastKind::Problem, text) if text != TOAST_TEXT_NO_PICTURE),
                "{failure:?}: got {got:?}"
            );
        }
    }
}

/// What a pin's menu or keys ask of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PinAction {
    /// Copy (Ctrl+C).
    Copy,
    /// Save as (Ctrl+S).
    SaveAs,
    Edit,
    /// Zoom 100% (Ctrl+0).
    Zoom100,
    /// Zoom in or out this many steps (Ctrl+plus, Ctrl+minus).
    ZoomBy(i32),
    /// The opacity, in percent (the menu's slider).
    Opacity(u8),
    Close,
    CloseAll,
    /// Open the pin's menu (the menu key).
    Menu,
    /// Let the mouse through the pin (its menu's "Click-through").
    ClickThrough,
    /// Bring back the last pin closed ("Restore closed pin", Ctrl+Shift+T).
    Restore,
    /// Hide every pin (its menu's "Hide all pins").
    HideAll,
}

/// What the pin menu's row `item` does, with the menu's opacity `opacity` then.
fn pin_menu_action(item: TrayItem, opacity: Option<u8>) -> Option<PinAction> {
    Some(match item {
        TrayItem::PinCopy => PinAction::Copy,
        TrayItem::PinSaveAs => PinAction::SaveAs,
        TrayItem::PinEdit => PinAction::Edit,
        TrayItem::PinZoom100 => PinAction::Zoom100,
        TrayItem::PinOpacity => PinAction::Opacity(opacity?),
        TrayItem::PinClose => PinAction::Close,
        TrayItem::PinCloseAll | TrayItem::ClosePins => PinAction::CloseAll,
        TrayItem::PinClickThrough => PinAction::ClickThrough,
        TrayItem::RestorePin => PinAction::Restore,
        TrayItem::PinHideAll | TrayItem::HidePins => PinAction::HideAll,
        _ => return None,
    })
}

/// What key `vk` (with Ctrl, Shift or not) does on a focused pin; Esc and the arrows it
/// handles itself.
fn pin_key(vk: u16, ctrl: bool, shift: bool) -> Option<PinAction> {
    // T: Ctrl+Shift+T brings the last closed pin back, as a browser's closed tab.
    if (vk, ctrl, shift) == (0x54, true, true) {
        return Some(PinAction::Restore);
    }
    Some(match (vk, ctrl) {
        // C, S; 0 and VK_NUMPAD0; VK_OEM_PLUS and VK_ADD; VK_OEM_MINUS and VK_SUBTRACT.
        (0x43, true) => PinAction::Copy,
        (0x53, true) => PinAction::SaveAs,
        (0x30 | 0x60, true) => PinAction::Zoom100,
        (0xBB | 0x6B, true) => PinAction::ZoomBy(1),
        (0xBD | 0x6D, true) => PinAction::ZoomBy(-1),
        // VK_APPS, the menu key.
        (0x5D, _) => PinAction::Menu,
        _ => return None,
    })
}
