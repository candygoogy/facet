//! Size, scale, theme, animation and the cursor.

use super::*;

impl State {
    pub(super) fn relayout(&mut self) {
        self.leave_spot();
        if let Ok(l) = single_layout(self.client, self.scale) {
            self.layout = l;
        }
        let formatting = self.markup.pinned_format().is_some()
            || matches!(
                self.markup.flyout.as_ref().map(|f| f.kind),
                Some(FlyoutKind::Caption(_))
            );
        self.markup.close_flyout();
        self.hide_tooltip();
        self.markup.set_row(self.scale, self.client.w as i32);
        if formatting {
            self.markup.open_format_bar(&self.layout);
        }
        self.picker_bar_again();
        self.place_question();
    }

    pub(super) fn resized(&mut self) {
        let size = frame_client_size(self.hwnd.0 as isize);
        if size == self.client || size.w == 0 || size.h == 0 {
            return;
        }
        self.client = size;
        if let Some(t) = self.target.as_mut()
            && let Err(e) = t.resize(size)
        {
            warn!("editor: cannot resize the swap chain: {e}");
        }
        self.relayout();
        self.place_frame_panel();
        if self.fitted {
            self.fit();
        } else {
            self.clamp();
        }
        self.whole = true;
        // At once, so the window never shows a stretched or missing frame while resized.
        self.place_chips();
        self.paint_logged(false);
    }

    /// WM_DPICHANGED, before the window takes its suggested rectangle (the window
    /// procedure applies it with the state free): the new scale, and the command row at
    /// it, so the least size asked for then is the new scale's.
    pub(super) fn dpi_changing(&mut self, scale: u32) {
        self.scale = scale;
        self.markup.set_row(self.scale, self.client.w as i32);
    }

    /// WM_DPICHANGED, after the window took its new rectangle (its WM_SIZE recorded the
    /// size): laid out again at the new scale.
    pub(super) fn dpi_changed(&mut self) {
        self.pacer.invalidate_display();
        self.relayout();
        // As in `resized`: the panel closed, and without a new size nothing else gives its room back.
        self.place_frame_panel();
        self.whole = true;
    }

    pub(super) fn min_size(&self, lp: LPARAM) {
        let bar = self.markup.natural_toolbar(self.scale);
        let row = command_row_min_width(&bar);
        // Low enough for every flyout to open under its button inside the window.
        let flyouts = command_row_min_height(&bar);
        let client = Rect {
            left: 0,
            top: 0,
            right: row,
            bottom: self.px(MIN_CLIENT_HEIGHT_DIP).max(flyouts),
        };
        let outer = frame_outer_for(client, self.scale * 96 / 100);
        snip_win::message_data::update::<MINMAXINFO>(lp, |info| {
            info.ptMinTrackSize.x = outer.right - outer.left;
            info.ptMinTrackSize.y = outer.bottom - outer.top;
        });
    }

    /// Windows' "Transparency effects" or energy saver may have changed: flyouts follow.
    pub(super) fn acrylic_changed(&mut self) {
        if self.acrylic_fixed {
            return;
        }
        self.set_acrylic(snip_win::acrylic_allowed());
    }

    fn set_acrylic(&mut self, now: bool) {
        if now != self.acrylic {
            self.acrylic = now;
            // Made again with the next frame, if it needs one.
            self.pinned_scene = None;
            self.make_flyout_scene();
            self.make_toast_scene();
            self.make_picker_scene();
            self.whole = true;
        }
    }

    /// Windows' "Animation effects" is `on` (read again when a setting changed): turned
    /// off, everything that moves is where it was going at once and nothing asks for
    /// frames; turned on, nothing replays.
    pub(super) fn animations_changed(&mut self, on: bool) {
        if on == self.animations {
            return;
        }
        self.animations = on;
        if !on {
            if self.spot.is_some() {
                self.spot_history(true);
                self.stop_spot_motion();
            }
            self.stop_frame_motion();
        }
        self.magnifier_fade.set_enabled(on);
        self.crop_motion.set_enabled(on);
        self.chip_copies.set_enabled(on);
        self.flyout_motion.set_enabled(on);
        self.row_looks.set_enabled(on);
        self.flyout_looks.set_enabled(on);
        self.tip_motion.set_enabled(on);
        self.zoom_chip_motion.set_enabled(on);
        self.words_motion.set_enabled(on);
        self.chips_motion.set_enabled(on);
        self.row_motion.set_enabled(on);
        self.question_motion.set_enabled(on);
        self.question_looks.set_enabled(on);
        if let Some(p) = &mut self.picker {
            p.motion.set_enabled(on);
        }
        if !on {
            self.zoom_glide = None;
            self.picker_leaving = None;
            if self.picker.is_none() {
                self.picker_scene = None;
            }
        }
        self.whole = true;
        self.schedule();
    }

    pub(super) fn theme_changed(&mut self) {
        self.dark = snip_win::is_dark_mode();
        self.accent = snip_render::contrast::accent_for_theme(self.dark);
        self.acrylic_changed();
        snip_win::set_dark_frame(self.hwnd.0 as isize, self.dark);
        self.whole = true;
    }

    pub(super) fn set_cursor(&self) {
        use crate::markup::LabelCursor;
        let shape = if let Some(cursor) = self.markup.held_label_cursor() {
            match cursor {
                LabelCursor::Text => IDC_IBEAM,
                LabelCursor::Handle(h) => cursor_of(h),
            }
        } else if self.pan_drag.is_some() {
            IDC_SIZEALL
        } else if let Some(d) = self.crop_drag {
            cursor_of(d.handle)
        } else if self.crop.is_none()
            && !self.markup.scan_text_on()
            && self.markup.tools.tool() != Tool::Text
        {
            IDC_ARROW
        } else if self.markup.scan_text_on() && self.crop.is_none() && self.markup.selecting_text()
        {
            IDC_IBEAM
        } else if let Some(here) = client_cursor_pos(self.hwnd) {
            if !self.over_controls(here)
                && let Some(on) = self.crop_on_screen()
                && let Some(h) = crop_handle_at(on, here, self.px(8.0))
            {
                cursor_of(h)
            } else if self.markup.editing_label()
                && !self.over_controls(here)
                && let Some(h) = self.markup.label_handle(self.picture_at(here))
            {
                cursor_of(h)
            } else if self.crop.is_none()
                && !self.over_controls(here)
                && self.chip_at(here).is_none()
                && self.on_picture(here)
                && if self.markup.scan_text_on() {
                    self.scan
                        .shared
                        .word_under(&self.text, self.picture_at(here))
                        .is_some()
                } else {
                    self.markup.tools.tool() == Tool::Text
                }
            {
                IDC_IBEAM
            } else {
                IDC_ARROW
            }
        } else {
            IDC_ARROW
        };
        // SAFETY: shared cached system cursor handle.
        unsafe { SetCursor(cached_system_cursor(shape)) };
    }
}

/// The resize cursor of a crop handle.
fn cursor_of(h: Handle) -> PCWSTR {
    match h {
        Handle::NW | Handle::SE => IDC_SIZENWSE,
        Handle::NE | Handle::SW => IDC_SIZENESW,
        Handle::N | Handle::S => IDC_SIZENS,
        Handle::E | Handle::W => IDC_SIZEWE,
        Handle::Body => IDC_SIZEALL,
    }
}

/// Cached shared system cursor handle for `shape` (`IDC_*`), loaded once per process so
/// `WM_SETCURSOR` on 1-8 kHz mice never repeats `LoadCursorW`.
fn cached_system_cursor(shape: PCWSTR) -> Option<HCURSOR> {
    const IDS: [PCWSTR; 7] = [
        IDC_ARROW,
        IDC_IBEAM,
        IDC_SIZEALL,
        IDC_SIZENESW,
        IDC_SIZENS,
        IDC_SIZENWSE,
        IDC_SIZEWE,
    ];
    static CACHE: OnceLock<[isize; 7]> = OnceLock::new();
    let handles = CACHE.get_or_init(|| {
        // SAFETY: shared system cursors; plain calls; handles live for the process.
        IDS.map(|id| unsafe { LoadCursorW(None, id) }.map_or(0, |h| h.0 as isize))
    });
    let i = IDS.iter().position(|id| id.0 == shape.0)?;
    let raw = handles[i];
    (raw != 0).then_some(HCURSOR(raw as *mut core::ffi::c_void))
}
