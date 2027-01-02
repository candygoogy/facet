//! What the app calls.

use super::*;

pub(super) fn single_layout(client: Size, scale: u32) -> Result<Layout, WinError> {
    Layout::new(vec![Monitor {
        id: MonitorId(0),
        bounds: Rect {
            left: 0,
            top: 0,
            right: client.w.max(1) as i32,
            bottom: client.h.max(1) as i32,
        },
        scale_percent: scale,
        hdr: false,
    }])
    .map_err(|_| WinError::new("editor: layout", windows::Win32::Foundation::E_FAIL.0))
}

impl Editor {
    #[cfg(test)]
    pub(crate) fn remove_mark_for_tests(&self, undo: bool) {
        let doc = &mut self.state.borrow_mut().markup.doc;
        assert!(if undo { doc.undo() } else { doc.clear() });
        assert!(uses_original_pixels(doc));
    }

    #[cfg(test)]
    pub(crate) fn copy_file_for_tests(&self) {
        let s = self.state.borrow();
        let ticket = ClipTicket::at_sequence(0);
        s.png_copies.as_ref().unwrap().copy(
            Arc::clone(&s.picture),
            ticket,
            s.copy_reply(Some(ticket)),
        );
    }

    #[cfg(test)]
    pub(crate) fn start_crop_for_tests(&self) {
        self.state.borrow_mut().start_crop();
    }

    pub(crate) fn set_imported_name(&self, name: Option<Arc<str>>) {
        self.state.borrow_mut().imported_name = name;
    }

    pub(crate) fn set_save_as_format(&self, format: ImageFormat) {
        self.state.borrow_mut().save_as_format = format;
    }

    pub(crate) fn transfer_name(&self) -> Option<Arc<str>> {
        self.state.try_borrow().ok()?.transfer_name()
    }

    pub(crate) fn set_png_copies(&self, copies: Rc<crate::app::PngCopies>) {
        self.state.borrow_mut().png_copies = Some(copies);
    }

    pub(crate) fn blocks_update(&self) -> bool {
        let Ok(s) = self.state.try_borrow() else {
            return true;
        };
        !s.closed
            && (s.file.is_none()
                || s.is_modified()
                || s.markup.editing_label()
                || s.markup.pressed()
                || s.markup.tools.in_progress().is_some()
                || s.crop.is_some())
    }

    /// Makes the renderer the editor windows opened without one share
    /// ([`EditorOptions::renderer`]) ahead of the first one, so opening one does not wait
    /// for a graphics device. Not needed with Core's renderer.
    pub fn prepare() -> Result<(), WinError> {
        own_renderer().map(drop)
    }

    /// Opens an editor window on `picture` (the corner card's, shared, not copied), with
    /// `file` the file it was saved to, if any.
    pub fn open_with(
        picture: Arc<Bitmap>,
        file: Option<PathBuf>,
        options: EditorOptions,
    ) -> Result<Editor, WinError> {
        Editor::open_while(picture, file, options, &|| true)
    }

    pub(crate) fn open_while(
        picture: Arc<Bitmap>,
        file: Option<PathBuf>,
        options: EditorOptions,
        still_waiting: &dyn Fn() -> bool,
    ) -> Result<Editor, WinError> {
        Editor::open_with_hooks(
            picture,
            file,
            options,
            EditorForegroundHooks::default(),
            still_waiting,
        )
    }

    pub(super) fn open_with_hooks(
        picture: Arc<Bitmap>,
        file: Option<PathBuf>,
        options: EditorOptions,
        fg_hooks: EditorForegroundHooks,
        still_waiting: &dyn Fn() -> bool,
    ) -> Result<Editor, WinError> {
        let opened = Instant::now();
        let renderer = match &options.renderer {
            Some(r) => Rc::clone(r),
            None => own_renderer()?,
        };
        // A graphics reset nobody has noticed yet: the new device for every window now.
        renderer.recover_if_lost()?;
        register_frame_class(CLASS, Some(window_proc))?;
        let (work, scale) = match options.near {
            Some(area) => work_area_for(area)?,
            // Retry the primary monitor lookup if a display change interrupts it.
            None => primary_work_area().or_else(|_| primary_work_area())?,
        };
        let size = window_size(picture.size, work, scale);
        let at = centred(size, work);
        // The size is the window as seen, title bar included; the frame's invisible
        // borders are added round it.
        let title = dip_to_px(32.0, scale);
        let client = Rect {
            left: at.left,
            top: at.top + title,
            right: at.right,
            bottom: at.bottom,
        };
        // A tall picture opens with its top showing ([`State::open_at_width`]): the first of
        // its tiles is made while the window and its swap chain are.
        let generation = renderer.generation();
        let early = if picture.size.h > 16_384
            && Zoom::fit_width(
                picture.size,
                fit_viewport(
                    canvas_area(client.size(), dip_to_px(COMMAND_ROW_DIP, scale)),
                    scale,
                ),
            )
            .is_some()
        {
            let image = renderer.image_of(&picture)?;
            image.prepare_row(0);
            Some(image)
        } else {
            None
        };
        let outer = frame_outer_for(client, scale * 96 / 100);
        let name = HSTRING::from(window_title(file.as_deref()));
        // SAFETY: the class is registered; the strings live through the call. The window
        // is destroyed by `Editor`'s drop or by its own close.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOREDIRECTIONBITMAP | WS_EX_APPWINDOW,
                CLASS,
                &name,
                WS_OVERLAPPEDWINDOW,
                outer.left,
                outer.top,
                outer.right - outer.left,
                outer.bottom - outer.top,
                None,
                None,
                None,
                None,
            )
        }
        .map_err(win("editor: CreateWindowExW"))?;
        // Not one on a device that another window's message replaced meanwhile.
        let early = early.filter(|_| generation == renderer.generation());
        let made = Editor::finish_open(
            hwnd,
            renderer,
            (picture, early),
            file,
            &options,
            opened,
            fg_hooks,
        );
        let editor = match made {
            Ok(e) => e,
            Err(e) => {
                // SAFETY: our window, made above, with no state pointer yet.
                let _ = unsafe { DestroyWindow(hwnd) };
                return Err(e);
            }
        };
        let mut show_ms = None;
        if options.show {
            if let Err(e) = snip_win::taskbar::identify(hwnd.0 as isize) {
                warn!("editor: cannot group taskbar button: {e}");
            }
            let show_started = Instant::now();
            // Full-screen verdict and verified HWND travel together (`Option<isize>`) and
            // are validated through the shared `decide_editor_foreground` guard so a switch
            // away from a game (or an earlier null read) can never target another app.
            let fs_before = (fg_hooks.full_screen_app)();
            // Device recovery and setup can outlive an open request. Dropping
            // the still-hidden editor destroys its window without taking focus.
            if !still_waiting() {
                return Err(WinError::new(
                    "editor: caller left",
                    windows::Win32::Foundation::E_ABORT.0,
                ));
            }
            (fg_hooks.show_window)(hwnd, SW_SHOWNORMAL);
            fg_hooks.after_show(hwnd, fs_before, None, |game, before| {
                editor
                    .state
                    .borrow_mut()
                    .queue_foreground_on_helper(game, before)
            });
            show_ms = Some(show_started.elapsed().as_secs_f64() * 1000.0);
        }
        let state = editor.state.borrow();
        info!(
            ms = state.first_frame.map(|d| d.as_secs_f64() * 1000.0),
            window_ms = state.open_steps[0],
            target_ms = state.open_steps[1],
            image_ms = state.open_steps[2],
            painted_ms = state.open_steps[3],
            show_ms,
            w = state.picture.size.w,
            h = state.picture.size.h,
            mica = state.mica,
            "editor: opened"
        );
        drop(state);
        Ok(editor)
    }

    pub(super) fn finish_open(
        hwnd: HWND,
        renderer: Rc<Renderer>,
        (picture, early): (Arc<Bitmap>, Option<Image>),
        file: Option<PathBuf>,
        options: &EditorOptions,
        opened: Instant,
        fg_hooks: EditorForegroundHooks,
    ) -> Result<Editor, WinError> {
        let since = |t: Instant| t.duration_since(opened).as_secs_f64() * 1000.0;
        let window_ms = since(Instant::now());
        let offscreen = cfg!(test) && hwnd == HWND::default();
        let (dark, mica, scale, client, target) = if offscreen {
            let size = Size { w: 1420, h: 800 };
            (true, false, 100, size, renderer.offscreen(size)?)
        } else {
            let dark = snip_win::is_dark_mode();
            let mica = mica_or_solid(hwnd.0 as isize, dark);
            let scale = frame_scale(hwnd.0 as isize);
            let client = frame_client_size(hwnd.0 as isize);
            let target = renderer.for_paced_window(hwnd.0 as isize, true)?;
            (dark, mica, scale, client, target)
        };
        let target_ms = since(Instant::now());
        // A picture taller or wider than one bitmap of the graphics card is held in tiles,
        // each made from `picture` (kept, not copied) as it is needed.
        let image = match early {
            Some(image) => image,
            None => renderer.image_of(&picture)?,
        };
        let image_ms = since(Instant::now());
        let full = Rect {
            right: picture.size.w as i32,
            bottom: picture.size.h as i32,
            ..Rect::default()
        };
        let style = options.style.unwrap_or_else(default_style);
        let mut markup = Markup::for_editor(full, style, scale, client.w as i32);
        if matches!(options.source, EditorSource::Capture) {
            markup.doc.set_capture_scale(scale);
        }
        markup.start_from(&options.tools.clone().unwrap_or_default());
        markup.set_text_tools(text_tools_for(options.text));
        let mut text = TextActions::new(options.text);
        text.opened_picture = matches!(options.source, EditorSource::Artwork | EditorSource::Paste);
        text.set_pen_hides(options.pen_hides);
        let animations = options
            .animations
            .unwrap_or_else(snip_win::animations_enabled);
        let state = State {
            automation: None,
            share_watch: None,
            #[cfg(test)]
            share_receiver: None,
            framing: None,
            frame_style: options.frame_style,
            capture_area: None,
            captured_parts: None,
            spot: None,
            picture_layer: RefCell::default(),
            hwnd,
            built_on: renderer.generation(),
            recover_after: None,
            renderer,
            target: Some(target),
            image: Some(image),
            picture,
            file,
            file_framed: false,
            save_as_format: ImageFormat::Png,
            imported_name: None,
            source: options.source,
            capture: None,
            markup,
            layout: single_layout(client, scale)?,
            scale,
            dark,
            accent: if offscreen {
                [0; 4]
            } else {
                snip_render::contrast::accent_for_theme(dark)
            },
            mica,
            client,
            zoom: Zoom { factor: 1.0 },
            pan: PointF { x: 0.0, y: 0.0 },
            fitted: true,
            wheel_rest: 0,
            crop: None,
            crop_drag: None,
            crop_motion: CropMotion::new(animations),
            crop_gone: None,
            pan_drag: None,
            pressing: false,
            press_boost: None,
            foreground_gate: ForegroundGate::new(),
            foreground_gen: 0,
            foreground_pending: None,
            fg_hooks,
            anim_boost: None,
            releasing: false,
            picked: [0; 4],
            picker: None,
            row_focus: None,
            flyout_focus: None,
            picker_format: ColorFormat::Hex,
            picker_copy_on_click: options.picker_copy_on_click,
            picker_copy_format: options.picker_copy_format,
            pins: options.pins,
            picker_last_copied: ColorFormat::Hex,
            picker_backdrop: snip_render::Backdrop::new(0.0),
            picker_scene: None,
            picker_ready: None,
            picker_opened: None,
            #[cfg(test)]
            picker_first_frame: None,
            magnifier: None,
            magnifier_fade: crate::picker::MagnifierFade::new(animations),
            painted: None,
            tooltip: None,
            zoom_chip: None,
            zoom_chip_until: opened,
            zoom_chip_key: None,
            tip_warm: None,
            hover_time_ms: if offscreen {
                400
            } else {
                snip_win::mouse_hover_time().as_millis() as u32
            },
            contrast_seen: snip_render::contrast::generation(),
            resting: None,
            tooltip_after: None,
            tracking_leave: false,
            last: None,
            parts: Vec::new(),
            merged: Vec::new(),
            whole: true,
            deferred: false,
            pacer: VrrPacer::new(),
            present_immediate_next: false,
            was_animating: false,
            waitable_stale: false,
            #[cfg(test)]
            stretch_samples: std::collections::VecDeque::new(),
            #[cfg(test)]
            recheck_samples: std::collections::VecDeque::new(),
            #[cfg(test)]
            pacer_clock: None,
            #[cfg(test)]
            frame_clock: None,
            frame_time: None,
            schedule_pending: false,
            frame_in_hand: false,
            wheeled: false,
            wheeling: false,
            wheel_until: opened,
            ink_stands_in: false,
            painted_zoom: 0.0,
            ink: None,
            auto: AutoCopy::default(),
            auto_ticket: if offscreen {
                ClipTicket::at_sequence(0)
            } else {
                ClipTicket::now()
            },
            picture_notice: None,
            auto_copy: options.auto_copy,
            copy_back: None,
            shared_output: SharedOutput::default(),
            row_copies: row_copy::Copies::default(),
            copy_due: false,
            copy_after: opened,
            saved_copy: None,
            copy_hold: AUTO_COPY_HOLD,
            answers: Arc::new(Answers::default()),
            text,
            scan: Scan::default(),
            copy_text: |text, answer| copy_text_then("editor", text, answer),
            copying_text: None,
            text_feedback: None,
            open_address: |a| open_address_now("editor", a),
            copy_image: copy_image_now,
            png_copies: None,
            requests: Vec::new(),
            show: options.show,
            closed: false,
            opened,
            first_frame: None,
            save_running: None,
            saving_to: None,
            saves_out: 0,
            failed_save: false,
            closing: false,
            open_steps: [window_ms, target_ms, image_ms, 0.0],
            #[cfg(test)]
            lose_paints: (0, 0),
            #[cfg(test)]
            fail_paint: false,
            #[cfg(test)]
            fail_flatten: false,
            #[cfg(test)]
            fail_timer: None,
            #[cfg(test)]
            test_picker_cancelled: None,
            #[cfg(test)]
            test_save_path: None,
            #[cfg(test)]
            hold_read_back: false,
            #[cfg(test)]
            save_gate: None,
            #[cfg(test)]
            release_at_join: None,
            #[cfg(test)]
            scheduled: None,
            #[cfg(test)]
            presented: None,
            #[cfg(test)]
            frame_ms: Vec::new(),
            backdrop: snip_render::Backdrop::new(0.0),
            toast: None,
            copied: CopiedCheck::default(),
            chip_copies: CopyFades::new(animations),
            animations,
            flyout_motion: Appearing::new(
                snip_render::FLYOUT,
                animations,
                snip_render::same_flyout,
            ),
            row_looks: BarLooks::new(animations),
            flyout_looks: FlyoutLooks::new(animations),
            zoom_glide: None,
            trace: EditorTrace::for_window(),
            trace_input_count: 0,
            trace_first_input_qpc: None,
            trace_last_input_qpc: None,
            trace_woke_qpc: None,
            trace_trigger: EditorTrigger::Direct,
            picker_leaving: None,
            tip_motion: Appearing::new(snip_render::TIP, animations, |_, _| true),
            zoom_chip_motion: Appearing::new(snip_render::TIP, animations, |_, _| true),
            words_motion: Appearing::new(snip_render::TIP, animations, Highlights::same_scan),
            chips_motion: snip_render::ChipAnimations::new(animations),
            row_motion: Appearing::new(snip_render::BLEND, animations, |a, b| {
                a.controls.len() == b.controls.len()
                    && a.controls
                        .iter()
                        .zip(&b.controls)
                        .all(|(x, y)| x.id == y.id)
            }),
            acrylic: options.acrylic.unwrap_or_else(snip_win::acrylic_allowed),
            acrylic_fixed: options.acrylic.is_some(),
            flyout_scene: None,
            pinned_scene: None,
            pinned_backdrop: snip_render::Backdrop::new(0.0),
            under: Vec::new(),
            #[cfg(test)]
            flyout_scenes: Cell::new(0),
            toast_backdrop: snip_render::Backdrop::new(0.0),
            toast_scene: None,
            #[cfg(test)]
            toast_scenes: 0,
            question: None,
            question_motion: Appearing::new(snip_render::DIALOG, animations, unsaved::same),
            question_looks: BarLooks::new(animations),
            question_backdrop: snip_render::Backdrop::new(0.0),
            scan_glow: None,
        };
        let editor = Editor {
            state: Box::new(RefCell::new(state)),
            share: None,
        };
        {
            let mut s = editor.state.borrow_mut();
            s.fit();
            s.open_at_width();
            s.sync_handle_scale();
            // The first frame, before the window shows: it opens with its content.
            s.paint_now()?;
            s.first_frame = Some(s.opened.elapsed());
            s.open_steps[3] = s.opened.elapsed().as_secs_f64() * 1000.0;
        }
        if !offscreen {
            let ptr = &raw const *editor.state as isize;
            // SAFETY: `ptr` points to the boxed state, which outlives the window: the pointer
            // is cleared before the window is destroyed and before the state is freed.
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr) };
        }
        Ok(editor)
    }

    /// Quit must consult this editor while a save can still change its clean point,
    /// even if Undo has taken it back to the previous one.
    pub fn is_modified(&self) -> bool {
        self.state.try_borrow().is_ok_and(|s| s.is_modified())
    }

    pub(crate) fn captured(&self, area: Option<Rect>, parts: crate::overlay_window::Retained) {
        self.state.borrow_mut().captured_parts = parts;
        self.state.borrow_mut().capture_area = area.filter(|r| r.width() > 0 && r.height() > 0);
    }

    pub(crate) fn track_capture(&self, id: u64) {
        self.state.borrow_mut().capture = Some(id);
    }

    pub(crate) fn capture_id(&self) -> Option<u64> {
        let s = self.state.try_borrow().ok()?;
        s.capture.filter(|_| !s.closed)
    }

    pub(crate) fn show_capture(&self) {
        if let Ok(mut s) = self.state.try_borrow_mut() {
            s.bring_forward("Open");
        }
    }

    /// Quit and sign-out both protect edits, fileless pastes and failed first saves.
    pub(crate) fn needs_save_on_exit(&self) -> bool {
        self.state.try_borrow().map_or(true, |s| {
            !s.closed && (s.is_modified() || s.needs_file(true))
        })
    }

    /// Stamp of this editor's unsaved work, or `None` when it has none.
    pub(crate) fn unsaved_stamp(&self) -> Option<u64> {
        use std::hash::{Hash, Hasher};
        let Ok(s) = self.state.try_borrow() else {
            return Some(u64::MAX);
        };
        if s.closed || !(s.is_modified() || s.needs_file(true)) {
            return None;
        }
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (s.hwnd.0 as isize).hash(&mut h);
        s.markup.doc.revision().hash(&mut h);
        s.markup.label_stamp().hash(&mut h);
        s.saves_out.hash(&mut h);
        s.failed_save.hash(&mut h);
        Some(h.finish())
    }

    /// Brings the window forward and asks to close it when Core or the session ends.
    /// True when the window closed; false while the question asks ([`Editor::asking`]),
    /// when the user cancelled, a save failed, or the window is busy (inside a dialog of
    /// its own).
    pub(crate) fn ask_close(&self) -> bool {
        let Ok(mut s) = self.state.try_borrow_mut() else {
            return false;
        };
        if s.closed {
            return true;
        }
        if s.closing {
            // Core quits or the session ends: the file is waited for.
            s.finish_closing(true);
            return s.closed;
        }
        s.bring_forward("ask_close");
        s.close_asked(true);
        // No message to the window brought this, so nothing else paints the question.
        if !s.closed {
            s.after_message();
        }
        s.closed
    }

    /// Whether the unsaved-changes question waits for an answer (or the window is busy
    /// inside a dialog of its own).
    pub fn asking(&self) -> bool {
        self.state.try_borrow().map_or(true, |s| s.asking())
    }

    /// Waits for the background saves still running and takes their answers, closing the
    /// window that only waited for them; false when one of them failed (the window says so).
    pub(crate) fn settle_saves(&self) -> bool {
        let Ok(mut s) = self.state.try_borrow_mut() else {
            return false;
        };
        let saved = s.finish_saves();
        if s.closing {
            s.finish_closing(saved);
        }
        saved
    }

    /// Whether the window, hidden already, only waits for its save to close. It comes back
    /// when that save fails.
    pub(crate) fn is_closing(&self) -> bool {
        self.state
            .try_borrow()
            .is_ok_and(|s| s.closing && !s.closed)
    }

    /// Whether the window is still open (the user has not closed it).
    pub fn is_open(&self) -> bool {
        self.state.try_borrow().map_or(true, |s| !s.closed)
    }

    /// The window's handle.
    pub fn hwnd(&self) -> isize {
        self.state.try_borrow().map_or(0, |s| s.hwnd.0 as isize)
    }

    /// The window's title.
    pub fn title(&self) -> String {
        self.state
            .try_borrow()
            .map(|s| window_title(s.file.as_deref()))
            .unwrap_or_default()
    }

    /// The active tool.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "used only by this crate's tests")
    )]
    pub(crate) fn tool(&self) -> Tool {
        self.state
            .try_borrow()
            .map_or(Tool::Select, |s| s.markup.tools.tool())
    }

    /// Whether a press on the canvas or a control is under way.
    pub(crate) fn pressed(&self) -> bool {
        self.state.try_borrow().is_ok_and(|s| s.markup.pressed())
    }

    /// The number of objects in the drawing, and whether one is being drawn or moved.
    pub fn drawing(&self) -> (usize, bool) {
        self.state.try_borrow().map_or((0, false), |s| {
            (
                s.markup.doc.objects().count(),
                s.markup.tools.in_progress().is_some(),
            )
        })
    }

    /// What the toast under the command row says, while it shows.
    pub fn toast(&self) -> Option<String> {
        let s = self.state.try_borrow().ok()?;
        s.toast_shown().map(|t| t.message.text.to_string())
    }

    /// Its picture was pinned to the screen: the toast under the command row says "Pinned
    /// to screen", with the Pin glyph. Nothing while the window is busy.
    pub(crate) fn say_pinned(&self) {
        if let Ok(mut s) = self.state.try_borrow_mut() {
            s.show_toast(ToastKind::Pinned, snip_render::TOAST_TEXT_PINNED.into());
        }
    }

    /// Its picture could not be pinned: the same toast says so.
    pub(crate) fn say_pin_failed(&self) {
        if let Ok(mut s) = self.state.try_borrow_mut() {
            s.show_toast(ToastKind::Problem, PIN_FAILED.into());
        }
    }

    /// What "Pin to screen" pins: the picture on the graphics card, its drawing, the part
    /// shown (the crop, else all of it, in picture pixels) and where that part is on the
    /// screen now (physical pixels, as the view shows it at its zoom). `None` while the
    /// window is busy or has no picture on the graphics card.
    pub fn pin_source(&self) -> Option<PinSource> {
        let mut s = self.state.try_borrow_mut().ok()?;
        let framed = if s.markup.doc.frame().is_some() {
            Some(s.frame_input(RowRead::Wait, None)?)
        } else if s.markup.doc.spotlight().is_some() {
            Some(SaveInput::Ready(s.output_pixels()?))
        } else {
            None
        };
        let image = s.image.clone()?;
        let part = s.markup.doc.crop().unwrap_or_else(|| s.full());
        let pixels = round_px(s.on_screen(part));
        let mut origin = POINT { x: 0, y: 0 };
        // SAFETY: our window; `origin` is a live local.
        let _ = unsafe { ClientToScreen(s.hwnd, &mut origin) };
        let shown = Rect {
            left: origin.x + pixels.left,
            top: origin.y + pixels.top,
            right: origin.x + pixels.right,
            bottom: origin.y + pixels.bottom,
        };
        let shown = if framed.is_some() {
            s.shown().whole_pixels().translate(origin.x, origin.y)
        } else {
            shown
        };
        Some(PinSource {
            opened_picture: framed.is_some() || s.text.opened_picture,
            framed,
            image,
            picture: Arc::clone(&s.picture),
            drawing: s.markup.doc.copy_for_painting(),
            part,
            shown,
        })
    }

    /// A copy of the drawing, for tests.
    pub fn document(&self) -> snip_draw::Document {
        self.state.try_borrow().map_or_else(
            |_| snip_draw::Document::new(Size { w: 0, h: 0 }),
            |s| s.markup.doc.clone(),
        )
    }

    /// The window point (client pixels) of the selected shape's rotation handle.
    pub fn rotation_handle(&self) -> Option<Point> {
        let s = self.state.try_borrow().ok()?;
        let snip_draw::Object::Shape(shape) = s.markup.selected_object()? else {
            return None;
        };
        let (handle, _) = snip_draw::rotation_handle(shape, s.markup.tools.handle_scale());
        let q = s.view().point(handle);
        Some(Point {
            x: q.x.floor() as i32,
            y: q.y.floor() as i32,
        })
    }

    /// The crop applied to the picture, in picture pixels.
    pub fn crop(&self) -> Option<Rect> {
        self.state
            .try_borrow()
            .ok()
            .and_then(|s| s.markup.doc.crop())
    }

    /// The zoom: screen pixels per picture pixel.
    pub fn zoom(&self) -> f32 {
        self.state.try_borrow().map_or(1.0, |s| s.zoom.factor)
    }

    /// For tests: the picture is saved to `path` in the background, once `gate` says so.
    #[cfg(test)]
    pub(crate) fn save_slowly_for_tests(&self, path: &Path, gate: std::sync::mpsc::Receiver<()>) {
        let mut s = self.state.borrow_mut();
        s.save_gate = Some(gate);
        assert!(s.save_to(path.to_path_buf(), ImageFormat::Png, Saving::Background));
    }

    /// Leave the completed write in the editor's inbox.
    #[cfg(test)]
    pub(crate) fn join_writer_for_tests(&self) {
        self.state.borrow_mut().join_save();
    }

    #[cfg(test)]
    pub(crate) fn save_on_close_for_tests(&self, path: &Path) {
        self.state.borrow_mut().test_save_path = Some(path.to_owned());
        self.answer_question_for_tests(snip_win::CloseChoice::Save);
    }

    /// For tests: the drawing gets an unsaved redaction.
    #[cfg(test)]
    pub(crate) fn mark_modified_for_tests(&self) {
        self.state
            .borrow_mut()
            .markup
            .doc
            .add(snip_draw::Object::Redaction(snip_draw::Redaction {
                rect: RectF {
                    left: 10.0,
                    top: 10.0,
                    right: 40.0,
                    bottom: 40.0,
                },
            }));
    }

    /// The window rectangle (client pixels) of command-row, flyout or colour picker's bar
    /// button `id`, of the picker's open menu's item `id`, or of the unsaved question's
    /// button `id` while it asks.
    pub fn control_rect(&self, id: ControlId) -> Option<Rect> {
        let s = self.state.try_borrow().ok()?;
        let bar = s
            .markup
            .shown_toolbar()
            .and_then(|b| b.controls.iter().find(|c| c.id == id));
        let flyout = s
            .markup
            .flyout
            .as_ref()
            .and_then(|f| f.controls.iter().find(|c| c.id == id));
        let picker = s.picker.as_ref().and_then(|k| {
            let items = k.bar.menu.items.iter().filter(|_| k.bar.menu_open());
            k.bar.controls.iter().chain(items).find(|c| c.id == id)
        });
        let question = s
            .question
            .as_ref()
            .and_then(|q| q.bar.controls.iter().find(|c| c.id == id));
        bar.or(flyout).or(picker).or(question).map(|c| c.rect)
    }

    /// The colour picker's bar, while the picker is the tool.
    pub fn picker_bar(&self) -> Option<Bar> {
        let s = self.state.try_borrow().ok()?;
        s.picker.as_ref().map(|k| k.bar.clone())
    }

    /// The colour the magnifier shows in its middle cell, while it shows.
    pub fn magnifier_centre(&self) -> Option<[u8; 4]> {
        let s = self.state.try_borrow().ok()?;
        let (_, cells) = s.magnifier.as_ref()?;
        let mid = MAGNIFIER_CELLS / 2;
        cells.pixel(mid, mid)
    }

    /// The open flyout's kind.
    pub fn flyout(&self) -> Option<FlyoutKind> {
        let s = self.state.try_borrow().ok()?;
        s.markup.flyout.as_ref().map(|f| f.kind)
    }

    /// Whether the flyout showing is acrylic, over the canvas under it.
    pub fn flyout_acrylic(&self) -> bool {
        self.state
            .try_borrow()
            .is_ok_and(|s| s.markup.flyout.is_some() && s.flyout_scene.is_some())
    }

    /// The window point (client pixels) over picture pixel `at`.
    pub fn window_point(&self, at: PointF) -> Option<Point> {
        let s = self.state.try_borrow().ok()?;
        let q = s.view().point(at);
        Some(Point {
            x: q.x.floor() as i32,
            y: q.y.floor() as i32,
        })
    }

    /// The last frame's pixels, for tests (premultiplied BGRA), painted whole again first.
    pub fn read_back(&self) -> Option<Bitmap> {
        let mut s = self.state.try_borrow_mut().ok()?;
        s.whole = true;
        let mut target = s.target.take()?;
        let painted = s.paint_into(&mut target, None);
        let pixels = painted.ok().and_then(|()| target.read_back().ok());
        let _ = target.present();
        s.target = Some(target);
        pixels
    }

    /// The capture's auto-save ended after this window opened from its card: a window
    /// still without a file takes `path` and its name in the title (More then offers Save
    /// over it); one the user has saved meanwhile keeps its own. Whether the drawing counts
    /// as modified does not change: the file holds the picture the window opened with.
    pub fn file_saved(&self, path: PathBuf) {
        let hwnd = {
            let Ok(mut s) = self.state.try_borrow_mut() else {
                return;
            };
            if s.closed || s.file.is_some() {
                return;
            }
            s.file = Some(path);
            s.file_framed = false;
            s.hwnd
        };
        let title = HSTRING::from(self.title());
        // SAFETY: our window, on this thread; the string lives through the call.
        let _ = unsafe { SetWindowTextW(hwnd, &title) };
    }

    /// Turns the automatic copy of edits on or off (`auto_copy_edits` changed).
    pub fn set_auto_copy(&self, on: bool) {
        if let Ok(mut s) = self.state.try_borrow_mut() {
            s.auto_copy = on;
            if !on {
                s.cancel_pending_picture();
            }
        }
    }

    /// Whether solid lines over a word or a code hide it (`[text] pen_hides_words` changed):
    /// the codes' chips show again, or go.
    pub(crate) fn set_pen_hides(&self, on: bool) {
        if let Ok(mut s) = self.state.try_borrow_mut() {
            s.text.set_pen_hides(on);
            s.schedule();
        }
    }

    #[cfg(test)]
    pub(crate) fn pen_hides(&self) -> bool {
        self.state.borrow().text.pen_hides()
    }

    /// The colour picker's "Copy on click" and its format, from the settings (they changed,
    /// or the toggle was turned in another window, the overlay's or an editor's); the
    /// picker's bar shows the toggle so.
    pub(crate) fn set_picker_options(&self, copy_on_click: bool, format: PickerCopyFormat) {
        if let Ok(mut s) = self.state.try_borrow_mut() {
            s.picker_copy_on_click = copy_on_click;
            s.picker_copy_format = format;
            if s.picker.is_some() {
                s.picker_bar_again();
                s.schedule();
            }
        }
    }

    /// Pin to screen (`[screenshots] pins`), from the settings: off, the "..." menu has no
    /// "Pin to screen" (an open one closes) and Ctrl+T does nothing.
    pub fn set_pins(&self, on: bool) {
        if let Ok(mut s) = self.state.try_borrow_mut()
            && s.pins != on
        {
            s.pins = on;
            if matches!(
                s.markup.flyout.as_ref().map(|f| f.kind),
                Some(FlyoutKind::More { .. })
            ) {
                s.markup.close_flyout();
                s.schedule();
            }
        }
    }

    /// What the window asks Core to do, since the last call.
    pub fn take_requests(&self) -> Vec<EditorRequest> {
        self.state
            .try_borrow_mut()
            .map(|mut s| std::mem::take(&mut s.requests))
            .unwrap_or_default()
    }

    /// Core could not open the screenshots folder this window asked for
    /// ([`EditorRequest::OpenFolder`]): the window says so in its toast, as the clip window
    /// says its own.
    pub(crate) fn folder_failed(&self) {
        if let Ok(mut s) = self.state.try_borrow_mut()
            && !s.closed
        {
            s.show_toast(ToastKind::Problem, FOLDER_FAILED.into());
        }
    }

    /// The handle to wait on before the next frame, when one waits for the display.
    pub fn frame_waits(&self) -> Option<HANDLE> {
        let s = self.state.try_borrow().ok()?;
        if s.closed || !s.deferred {
            return None;
        }
        s.pacer
            .cooldown_handle()
            .or_else(|| s.target.as_ref().and_then(Target::frame_waitable))
    }

    /// Paints the frame that waits, when `signalled` is this window's handle from
    /// [`Editor::frame_waits`] (whose signal the wait took), or `None` (the wait timed out),
    /// or the swap chain is ready anyway.
    pub fn on_frame(&self, signalled: Option<HANDLE>) {
        self.on_frame_timed(signalled, Instant::now(), None);
    }

    /// Like [`Editor::on_frame`], reusing the loop's `woke` timestamp and carrying `woke_qpc`
    /// when the editor's frame trace is on.
    pub(crate) fn on_frame_timed(
        &self,
        signalled: Option<HANDLE>,
        woke: Instant,
        woke_qpc: Option<i64>,
    ) {
        let Ok(mut s) = self.state.try_borrow_mut() else {
            return;
        };
        if s.closed || !s.deferred {
            return;
        }
        if let Some(cd) = s.pacer.cooldown_handle() {
            // An armed VRR drag cooldown timer is exclusive: foreign wakes (e.g. a toast or
            // second editor), early wait timeouts, and a stale timer wake whose handle was
            // rearmed during message draining must not fall into the waitable Ready/Timeout
            // branches or consume the newly armed deadline. Only a due cooldown wake (at or
            // past the current deadline within `DUE_SLACK`) may fire it.
            let trigger = if signalled == Some(cd) && s.pacer.cooldown_due(woke) {
                s.pacer.take_cooldown();
                Some(EditorTrigger::Cooldown)
            } else if signalled.is_none() && s.pacer.cooldown_due(woke) {
                s.pacer.disarm_cooldown();
                Some(EditorTrigger::Timeout)
            } else {
                None
            };
            let Some(trigger) = trigger else {
                return;
            };
            if s.pacer.is_vrr_active() && s.driven() {
                s.present_immediate_next = true;
            }
            if s.trace.is_some() {
                s.trace_trigger = trigger;
                s.trace_woke_qpc = woke_qpc.or_else(|| Some(vblank_guard::qpc_now()));
            }
            s.paint_logged(false);
            return;
        }
        let mine = s.target.as_ref().and_then(Target::frame_waitable);
        let (trigger, took_signal) = if signalled.is_some() && signalled == mine {
            (Some(EditorTrigger::Signal), true)
        } else if signalled.is_none() {
            (Some(EditorTrigger::Timeout), false)
        } else if s.target.as_mut().is_some_and(Target::frame_ready) {
            (Some(EditorTrigger::Ready), true)
        } else {
            (None, false)
        };
        if let Some(trigger) = trigger {
            if trigger == EditorTrigger::Signal {
                if s.waitable_stale {
                    // Drain any extra semaphore credits released by prior SyncInterval=0
                    // retirements so a transition back to waitable animation pacing cannot
                    // burst back-to-back frames inside one refresh.
                    let _ = s.target.as_mut().map(Target::frame_ready);
                    if !s.pacer.is_vrr_active() {
                        s.waitable_stale = false;
                    }
                }
                if s.show && !s.pacer.is_vrr_active() {
                    let hwnd = s.hwnd;
                    s.pacer.ensure_nominal(hwnd);
                    if s.pacer.on_signal_wake(woke) {
                        let (sample, comp) = s.sample_for_stretch();
                        let _ =
                            s.pacer
                                .observe_stretch(woke, sample, comp, vblank_guard::qpc_freq());
                    }
                }
            }
            if s.trace.is_some() {
                s.trace_trigger = trigger;
                s.trace_woke_qpc = woke_qpc.or_else(|| Some(vblank_guard::qpc_now()));
            }
            s.paint_logged(took_signal);
        }
    }

    /// Follows a graphics reset another window saw first (Core calls it when the shared
    /// renderer's [`Renderer::generation`] changed): the swap chain and the picture are made
    /// again on the new device and the window repaints. Nothing when they are on the
    /// device in use.
    pub(crate) fn follow_device(&self) {
        let Ok(mut s) = self.state.try_borrow_mut() else {
            return;
        };
        if s.closed || !s.needs_recovery() {
            return;
        }
        // A reset this editor handled can bring Core back here in
        // the same turn. Preserve the retry if this device is not ready.
        if let Some((after, generation)) = s.recover_after
            && generation == s.renderer.generation()
            && s.frame_now() < after
        {
            return;
        }
        if s.recover() {
            s.paint_logged(false);
        }
    }
}

impl Drop for Editor {
    fn drop(&mut self) {
        self.cancel_share();
        let (hwnd, closed) = {
            let mut s = self.state.borrow_mut();
            s.cancel_foreground_helper();
            // Quit drops a clean editor directly. Its save may have answered
            // before the automatic copy's hold ended or its picture was read back.
            if !s.closed && (s.saved_copy.is_some() || s.copy_back.is_some()) {
                s.flush_closing_copy();
            }
            // A manual copy can still be assembling its rows.
            s.row_copies.finish();
            // Core may end next: a file asked for is written first.
            s.join_save();
            (s.hwnd, s.closed)
        };
        if !closed && hwnd != HWND::default() {
            // SAFETY: our window, on its own thread; the state pointer is cleared first so
            // no message reaches the state while it is destroyed.
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(hwnd);
            }
        }
    }
}
