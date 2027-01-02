//! Keys and buttons, and what each does.

use super::*;

impl State {
    /// The overlay closes for `reason`, which is not the user's: a selection with something
    /// drawn on it (a caption being typed too) goes out as Copy sends it, the windows hidden
    /// at once. False, and nothing done, without one.
    pub(super) fn copy_drawing(&mut self, reason: CloseReason) -> bool {
        let Some(token) = Self::closed_commit_token(reason) else {
            return false;
        };
        let Some(s) = self.session.as_mut().filter(|s| s.is_snip()) else {
            return false;
        };
        let Some(region) = s.selection.region().cloned() else {
            return false;
        };
        let Some(drawing) = capture_drawing(s) else {
            return false;
        };
        info!(
            reason = reason.describe(),
            "overlay closed; what was drawn is copied"
        );
        s.zone_log.outcome = Some(reason.describe());
        self.closed_copy = true;
        let result = OverlayResult::Copy(region, Some(drawing));
        self.close_with_result(result, Closing::Forced(reason), token);
        true
    }

    /// The keys that can finish a snip with Ctrl.
    pub(super) fn image_key(&self, vk: u16) -> bool {
        vk == u16::from(b'C') || vk == u16::from(b'S') || (vk == u16::from(b'T') && self.pins)
    }

    /// A key press with the modifiers `mods`; true when the overlay used it.
    pub(super) fn on_key(&mut self, vk: u16, mods: Mods) -> bool {
        if !self.key_from_hook
            && self.needs_bound_guard()
            && !self.guard_game_input(vk == VK_ESCAPE.0)
        {
            return false;
        }
        // A disabled shortcut must leave the caption and its local history intact.
        if mods.ctrl && vk == u16::from(b'T') && !self.pins {
            return false;
        }
        if let Some(s) = &mut self.session
            && s.markup.caption_menu_key(vk)
        {
            if mods.ctrl {
                s.markup.dismiss_caption_menu();
                s.flyout_focus = None;
            } else {
                if vk == VK_ESCAPE.0 {
                    s.markup.dismiss_caption_menu();
                    s.flyout_focus = None;
                    self.redraw();
                } else {
                    self.toolbar_key(vk, mods);
                }
                return true;
            }
        }
        if let Some(s) = &mut self.session
            && (s.markup.editing_label() || s.markup.format_field())
        {
            // Let Windows compose Alt+numpad codes. The character arrives
            // as WM_CHAR on Alt release, after the last digit.
            if mods.alt && !mods.ctrl && (0x60..=0x69).contains(&vk) {
                return false;
            }
            // The context-menu key or Shift+F10.
            if !mods.ctrl
                && (vk == 0x5D || (vk == 0x79 && mods.shift))
                && s.markup.caption_menu_by_key(
                    snip_render::ViewTransform::IDENTITY,
                    &self.layout,
                    Some(s.bar.rect),
                )
            {
                self.focus_flyout(None);
                return true;
            }
            if let Some(effect) = s.markup.label_key(
                vk,
                mods.ctrl,
                mods.shift,
                mods.alt || (mods.ctrl && key_down(VK_MENU.0)),
            ) {
                self.drawn(effect, false);
                return true;
            }
            if !is_modifier(vk) {
                let effect = s.markup.finish_label(true);
                self.drawn(effect, false);
            }
        }
        let image_key = mods.ctrl && self.image_key(vk);
        // Shift can be the second modifier of Ctrl+Shift+C. Keep the
        // painted zone until a chord uses it or either modifier goes up.
        if !is_ctrl(vk)
            && !is_shift(vk)
            && (!image_key || (mods.shift && vk != u16::from(b'C')) || mods.alt)
        {
            self.cancel_zone_shortcut();
        }
        self.hide_tip();
        self.hide_hint();
        // A shortcut with Ctrl (not an arrow: those nudge with it) shows no lens for that
        // hold of Ctrl.
        if mods.ctrl && !is_modifier(vk) && !is_arrow(vk) {
            self.ctrl_chord();
        }
        let Some(s) = &mut self.session else {
            return false;
        };
        // Right after a start-over, Ctrl+Z brings back what it cleared; any other key (not
        // a modifier on its own) lets it go.
        if !is_modifier(vk) {
            // The user acts in the overlay: a focus loss from now on is theirs.
            s.handover = None;
            let start_over = s.start_over.take();
            if let Some(StartedOver {
                selection,
                markup,
                words,
            }) = start_over
                && mods.ctrl
                && vk == u16::from(b'Z')
                && s.press.is_none()
                && !s.is_picker()
            {
                s.selection.restore(selection);
                s.markup.restore(markup);
                match words {
                    // The words come back with Scan text mode as it was; their highlights
                    // repaint.
                    Some((state, mut scan)) => {
                        scan.shared.revision = scan.shared.revision.max(s.scan.shared.revision) + 1;
                        s.scan = scan;
                        self.text.restore(state);
                    }
                    // No words went with the start-over: Scan text starts again from a click.
                    None => s.markup.set_scan_text(false),
                }
                self.drawn(Effect::Changed, true);
                self.apply(Outcome::Redraw);
                return true;
            }
        }
        // Access keys come first: with the tips shown a letter is theirs, and Esc hides them.
        if self.access_key(vk, mods) {
            return true;
        }
        let Some(s) = &mut self.session else {
            return false;
        };
        let menu_open = s.bar.menu_open();
        let Mods { ctrl, shift, alt } = mods;
        if s.is_picker() {
            return self.picker_key(vk, mods);
        }
        // The Quick markup toolbar's focus and its flyout's, where they are.
        if self.toolbar_key(vk, mods) {
            return true;
        }
        // With a shape selected the arrows (not Alt+Down: the mode menu) are the shape's,
        // before keyboard selection, the pointer's nudge and the mode menu.
        if self.shape_arrow(vk, mods) {
            return true;
        }
        let Some(s) = &mut self.session else {
            return false;
        };
        let region = s.selection.region().cloned();
        // While the capture bar is away its buttons take no keys: no focus on one of them,
        // Tab and Alt+Down do not reach it.
        let away = bar_away(s);
        if away
            && s.focus
                .is_some_and(|f| s.bar.controls.iter().any(|c| c.id == f))
        {
            s.focus = None;
        }
        match vk {
            v if (v == VK_TAB.0 || (v == VK_DOWN.0 && alt)) && away => return false,
            v if v == VK_ESCAPE.0 => {
                if menu_open {
                    s.bar.key(s.focus, MenuKey::Escape);
                    self.refresh_zone();
                    self.redraw();
                } else if s.press == Some(Press::Markup) && s.markup.holds_tool() {
                    // A stroke or a shape under way goes; the overlay stays.
                    let effect = s.markup.cancel();
                    self.drawn(effect, true);
                } else if s.markup.close_flyout() {
                    self.redraw();
                } else if !self.end_keyboard_selection(false) {
                    if self
                        .session
                        .as_ref()
                        .is_some_and(Session::can_return_to_snip)
                    {
                        if !self.clear_active_extraction() {
                            self.close_extractor();
                        }
                    } else {
                        // Keyboard selection takes the first Esc; the next closes. On a standing
                        // selection, moved by the arrows or not, the first closes.
                        let hook = self.key_from_hook;
                        self.cancel_by(Cancel::Escape { hook });
                    }
                }
            }
            v if v == VK_RETURN.0 || v == VK_SPACE.0 => {
                let key = if v == VK_RETURN.0 {
                    MenuKey::Enter
                } else {
                    MenuKey::Space
                };
                if menu_open || s.focus.is_some_and(|f| s.bar.is_dropdown(f)) {
                    let response = s.bar.key(s.focus, key);
                    self.respond(response);
                } else if let Some(id) = s.focus {
                    self.activate(id);
                } else if key == MenuKey::Enter && s.selection.keyboard_rect().is_some() {
                    // Enter selects keyboard selection's rectangle, as a release would.
                    self.end_keyboard_selection(true);
                } else if key == MenuKey::Enter && region.is_none() {
                    // With nothing selected, Enter starts keyboard selection (Rectangle).
                    self.start_keyboard_selection();
                } else if key == MenuKey::Enter && region.is_some() && s.is_recording() {
                    self.start_recording();
                } else if let (MenuKey::Enter, Some(region), true) = (key, region, s.is_snip()) {
                    self.commit_selection(region, OverlayResult::Copy);
                } else if key == MenuKey::Space {
                    // Rectangle mode's zones go quiet for this capture, or come back.
                    self.toggle_zones_mute();
                }
            }
            v if v == VK_DOWN.0 && alt => {
                let response = s.bar.key(s.focus, MenuKey::AltDown);
                self.respond(response);
            }
            v if (v == VK_UP.0 || v == VK_DOWN.0) && menu_open => {
                let key = if v == VK_UP.0 {
                    MenuKey::Up
                } else {
                    MenuKey::Down
                };
                s.bar.key(s.focus, key);
                self.redraw();
            }
            v if v == VK_TAB.0 => {
                s.focus = Some(s.bar.next_focus(s.focus, shift));
                self.redraw();
            }
            // With words selected, Ctrl+C copies them and the overlay stays.
            v if ctrl
                && v == u16::from(b'C')
                && s.markup.scan_text_on()
                && s.scan.shared.selected.is_some() =>
            {
                self.copy_selected_text();
            }
            // The Text extractor never copies or saves the picture: Ctrl+C with
            // no word selected copies all the text, Ctrl+S and Ctrl+E do nothing.
            v if ctrl && v == u16::from(b'C') && s.is_extractor() => self.copy_all_text(),
            v if ctrl
                && (v == u16::from(b'S') || v == u16::from(b'E') || v == u16::from(b'T'))
                && s.is_extractor() => {}
            v if ctrl && v == u16::from(b'A') => {
                if !s.markup.scan_text_on() {
                    return false;
                }
                self.select_all_words();
            }
            // The Record side copies, saves and draws nothing.
            v if ctrl
                && s.is_recording()
                && (v == u16::from(b'C')
                    || v == u16::from(b'S')
                    || v == u16::from(b'T')
                    || v == u16::from(b'E')
                    || v == u16::from(b'Z')
                    || v == u16::from(b'Y')) => {}
            v if image_key => {
                let result = if v == u16::from(b'C') {
                    s.copy_action(shift && !alt)
                } else if v == u16::from(b'S') {
                    OverlayResult::SaveAs
                } else {
                    OverlayResult::Pin
                };
                if let Some(region) = region {
                    self.commit_selection(region, result);
                } else if s.zones.ctrl_at.take().is_some()
                    && s.press.is_none()
                    && s.focus.is_none()
                    && !menu_open
                    && s.is_snip()
                    && let Some(rect) = s.selection.zone()
                {
                    if let Some(token) = self.guard_commit_result() {
                        self.finish_result(result(Region::Rect(rect), None), token);
                    }
                } else {
                    #[cfg(feature = "test-hooks")]
                    if v == u16::from(b'C') {
                        s.copy_ignored = true;
                    }
                }
            }
            v if ctrl && v == u16::from(b'E') => self.toggle_quick_markup(),
            // Ctrl+U chooses Blur ("Blur (Ctrl + U)"), with the toolbar shown.
            v if ctrl && v == u16::from(b'U') => match s.markup.choose_blur(&self.layout) {
                Some(effect) => self.drawn(effect, true),
                None => return false,
            },
            // Ctrl+W chooses Select ("Select (Ctrl + W)"), with the toolbar shown.
            v if ctrl && v == u16::from(b'W') => match s.markup.choose_select(&self.layout) {
                Some(effect) => self.drawn(effect, true),
                None => return false,
            },
            // Undo cancels a stroke under way first: the rest of its drag
            // draws nothing.
            v if ctrl && v == u16::from(b'Z') => {
                let effect = s.markup.undo();
                self.drawn(effect, false);
            }
            v if ctrl && v == u16::from(b'Y') => {
                let effect = s.markup.redo();
                self.drawn(effect, false);
            }
            v if v == VK_DELETE.0 && !s.is_recording() => {
                if s.markup.delete_selected() {
                    self.drawn(Effect::Changed, true);
                }
            }
            // During keyboard selection, and on a standing rectangle, the arrows move and
            // resize it, Ctrl+arrows by ten.
            v if !alt && self.keyboard_selection_has_arrows() => {
                return self.keyboard_selection_arrow(v, ctrl, shift);
            }
            // On a standing freeform shape they do nothing: the pointer stays still too.
            v if !alt && is_arrow(v) && self.freeform_stands() => {}
            // Before the press and during a drag, the arrows nudge the pointer in Rectangle
            // and Freeform modes, with Ctrl held too ([`State::nudge`]).
            v if !alt => return self.nudge(v, shift),
            _ => return false,
        }
        true
    }

    pub(super) fn respond(&mut self, response: BarResponse) {
        match response {
            BarResponse::Activated(id) => self.activate(id),
            BarResponse::Handled | BarResponse::Ignored => {
                self.refresh_zone();
                self.redraw();
            }
        }
    }

    pub(super) fn activate(&mut self, id: ControlId) {
        self.activate_click(id, false);
    }

    pub(super) fn activate_click(&mut self, id: ControlId, shift: bool) {
        let Some(s) = &mut self.session else { return };
        let region = s.selection.region().cloned();
        let picked = id.mode();
        // A frame from a different mode must never arm a Rectangle shortcut.
        if picked.is_some()
            || matches!(
                id,
                ControlId::Photo
                    | ControlId::Video
                    | ControlId::ToolColorPicker
                    | ControlId::ToolTextExtractor
                    | ControlId::Back
            )
        {
            s.highlight_shown = None;
            s.zones.ctrl_at = None;
        }
        if let Some(mode) = picked {
            if s.press == Some(Press::Markup) {
                s.ink = None;
            }
            let effect = s.markup.leave_drawing();
            self.drawn(effect, false);
            let Some(s) = &mut self.session else { return };
            // After a keyboard choice, Enter starts or confirms the selection.
            if s.is_snip() {
                s.focus = None;
            }
            s.markup.toolbar = None;
            s.markup.close_flyout();
            s.magnetic.end_drag();
            s.markup
                .set_record_action(s.mode.record_action(self.video_available, mode));
            // Moves over the menu bypass the selection. Full screen needs the monitor
            // under the pointer now, even if its last canvas position was elsewhere.
            if mode == Mode::FullScreen
                && (s.is_snip() || s.is_recording())
                && let Some(p) = s.last_pointer
            {
                s.selection.on_pointer(Pointer::Move(p));
            }
            let outcome = s.selection.set_mode(mode);
            if mode == Mode::Window {
                self.sync_window_list();
            }
            self.apply(outcome);
            if mode == Mode::Rectangle {
                self.prefetch_zones();
            }
            if matches!(mode, Mode::Rectangle | Mode::Window) {
                self.poll_cards();
            }
            return;
        }
        if self.activate_video(id) {
            return;
        }
        let Some(s) = &mut self.session else { return };
        match id {
            ControlId::QuickMarkup => self.toggle_quick_markup(),
            ControlId::ToolColorPicker => self.open_picker(),
            ControlId::ToolTextExtractor => self.open_extractor(),
            ControlId::Back => {
                if s.is_picker() {
                    self.close_picker();
                } else if s.can_return_to_snip() {
                    self.close_extractor();
                }
            }
            ControlId::FormatHex | ControlId::FormatRgb => {
                if let (Some(p), Some(format)) = (s.picker_mut(), ColorFormat::of(id)) {
                    p.format = format;
                    self.picker_format = format;
                    // The format chosen on the bar is the one `last` copies from now on.
                    self.picker_last_copied = format;
                }
                self.picker_bar();
                self.redraw();
            }
            ControlId::HexValue | ControlId::RgbValue => {
                if let Some(p) = s.picker()
                    && p.value().is_some()
                {
                    // Copied by hand: `last` copies in this format from now on.
                    self.picker_last_copied = p.format;
                    let colour = snip_render::ToastColour {
                        color: p.color,
                        format: p.format,
                    };
                    let at = s.bar.rect;
                    if let Some(token) = self.guard_commit_result() {
                        self.finish_result(OverlayResult::ColorCopied { colour, at }, token);
                    }
                }
            }
            ControlId::CopyOnClick => {
                self.picker_copy_on_click = !self.picker_copy_on_click;
                self.copy_on_click_changed = Some(self.picker_copy_on_click);
                self.picker_bar();
                self.redraw();
            }
            ControlId::Close => self.cancel_by(Cancel::CloseButton),
            ControlId::Discard => self.cancel_by(Cancel::DiscardButton),
            // A toggle: a second click ends Scan text mode.
            ControlId::ScanText if s.markup.scan_text_on() => self.leave_scan_text(),
            ControlId::ScanText => self.start_scan(),
            ControlId::CopyAllText => self.copy_all_text(),
            ControlId::CopySelectedText => self.copy_selected_text(),
            ControlId::QuickRedact => self.quick_redact(),
            ControlId::ExtractorAutoCopy | ControlId::ExtractorRemoveLineBreaks => {
                self.toggle_extractor(id);
            }
            ControlId::Copy => {
                if let Some(region) = region {
                    let action = s.copy_action(shift);
                    self.commit_selection(region, action);
                }
            }
            ControlId::Save => {
                if let Some(region) = region {
                    self.commit_selection(region, OverlayResult::SaveAs);
                }
            }
            ControlId::Pin => {
                if let Some(region) = region {
                    self.commit_selection(region, OverlayResult::Pin);
                }
            }
            // The drop-down opens on its own.
            _ => self.redraw(),
        }
    }

    fn toggle_quick_markup(&mut self) {
        if self.session.as_ref().is_none_or(|s| !s.is_snip()) {
            return;
        }
        self.cancel_scan();
        let Some(s) = &mut self.session else { return };
        let SessionMode::Snip { quick_markup, .. } = &mut s.mode else {
            return;
        };
        s.markup.set_scanning(false);
        s.markup.set_scan_text(false);
        *quick_markup = !*quick_markup;
        let on = *quick_markup;
        if let Some(c) = s
            .bar
            .controls
            .iter_mut()
            .find(|c| c.id == ControlId::QuickMarkup && c.state != ControlState::Disabled)
        {
            c.state = if on {
                ControlState::Checked
            } else {
                ControlState::Normal
            };
        }
        self.redraw();
    }

    pub(super) fn apply(&mut self, outcome: Outcome) {
        // Any change of the selection (a move, a resize, a new one) drops its words and a
        // scan under way, and ends Scan text mode.
        if let Some(s) = &self.session
            && let Some(scanned) = &s.scan.region
            && s.selection.region() != Some(scanned)
        {
            self.cancel_scan();
            if let Some(s) = &mut self.session {
                s.markup.set_scan_text(false);
                // The Text extractor's glow and words go with them.
                s.extraction = Extraction::default();
            }
        }
        let Some(s) = &mut self.session else { return };
        // A menu opened by keys before a drag sent the capture bar away closes with it, so
        // the next click is the screen's, not swallowed by a menu no one sees.
        if s.bar.menu_open() && bar_away(s) {
            s.bar.close_menu();
        }
        match outcome {
            Outcome::None => {}
            Outcome::Redraw => {
                // No region (a new selection drawn in place of it, or cleared): no toolbar.
                // The release places a new one for the new selection.
                if s.selection.region().is_none() {
                    s.markup.toolbar = None;
                    s.markup.close_flyout();
                }
                // A move or resize of the selection: the toolbar follows it.
                let bounds = s.selection.region().map(Region::bounds);
                let dragging = s.press == Some(Press::Selection);
                let step = s
                    .markup
                    .toolbar
                    .as_ref()
                    .map(|strip| strip_step(strip, bounds, dragging));
                match step {
                    None | Some(StripStep::Keep) => {}
                    Some(StripStep::Hide) => {
                        if let Some(strip) = &mut s.markup.toolbar {
                            strip.hidden = true;
                        }
                        s.markup.close_flyout();
                    }
                    Some(StripStep::Show) => {
                        if let Some(strip) = &mut s.markup.toolbar {
                            strip.hidden = false;
                            strip.bar.hover(cursor_pos());
                        }
                    }
                    Some(StripStep::Place(bounds)) => {
                        s.markup.close_flyout();
                        s.markup
                            .set_picked_window(s.selection.picked_window().map(|w| w.bounds));
                        s.markup.place_toolbar(&self.layout, bounds);
                        s.markup.hover(cursor_pos());
                    }
                }
                self.redraw();
            }
            Outcome::Cancelled => self.cancel_by(Cancel::Selection),
            Outcome::Selected(region) => match s.mode {
                // The Text extractor reads the rectangle's text instead.
                SessionMode::Extractor { .. } => self.extract(),
                // The Record side: in combined capture mode (Win+Shift+R), selecting an area
                // starts recording immediately; in classic mode, show the Start bar.
                SessionMode::Record {
                    instant_record: true,
                    ..
                } => self.start_recording(),
                SessionMode::Record {
                    instant_record: false,
                    ..
                } => {
                    s.markup
                        .set_picked_window(s.selection.picked_window().map(|w| w.bounds));
                    s.markup.place_toolbar(&self.layout, region.bounds());
                    self.redraw();
                }
                SessionMode::Picker { .. } => {}
                SessionMode::Snip { .. } => {
                    if !s.keeps_selection() {
                        if let Some(Ok(found)) =
                            s.hidden_scan.as_ref().map(mpsc::Receiver::try_recv)
                        {
                            s.hidden_scan = None;
                            s.hidden_scan_clear = found.is_none();
                        }
                        // This new selection goes straight out: nothing is drawn.
                        if let Some(token) = self.guard_commit_result() {
                            self.finish_result(OverlayResult::Copy(region, None), token);
                        }
                        return;
                    }
                    s.markup.set_record_action(
                        s.mode
                            .record_action(self.video_available, s.selection.mode()),
                    );
                    let bounds = region.bounds();
                    s.markup
                        .set_picked_window(s.selection.picked_window().map(|w| w.bounds));
                    s.markup.place_toolbar(&self.layout, bounds);
                    self.redraw();
                }
            },
        }
    }
}

/// A mouse button pressed or let go on an overlay shown [`Activation::Unfocused`], whose
/// `SetCapture` may not take while another program is in front: one line per press and
/// release, with whether the window holds the mouse capture as the message comes.
pub(super) fn log_unfocused_button(hwnd: HWND, msg: u32) {
    let (button, down) = match msg {
        WM_LBUTTONDOWN => ("left", true),
        WM_LBUTTONUP => ("left", false),
        WM_RBUTTONDOWN => ("right", true),
        WM_RBUTTONUP => ("right", false),
        _ => ("middle", true),
    };
    // SAFETY: plain call.
    let captured = unsafe { GetCapture() } == hwnd;
    info!(
        button,
        down, captured, "overlay: a mouse button without the focus"
    );
}

/// A standing selection keeps its visible edits even if Quick markup was turned off
/// for the next selection. Finish a tool's drag where it last went before copying.
pub(super) fn capture_drawing(s: &mut Session) -> Option<Document> {
    if s.press == Some(Press::Markup) && s.markup.holds_tool() {
        s.ink = None;
        let _ = s.markup.finish_drag();
    }
    s.markup.take_drawing()
}

/// Ctrl, either one or neither said.
pub(super) fn is_ctrl(vk: u16) -> bool {
    [VK_CONTROL, VK_LCONTROL, VK_RCONTROL]
        .iter()
        .any(|k| k.0 == vk)
}

pub(super) fn is_shift(vk: u16) -> bool {
    [VK_SHIFT, VK_LSHIFT, VK_RSHIFT].iter().any(|k| k.0 == vk)
}

/// Shows `bar`'s button `id` pressed (a checked one keeps its look).
pub(super) fn press_look(bar: &mut Bar, id: ControlId) {
    if let Some(c) = bar.controls.iter_mut().find(|c| c.id == id)
        && c.state != ControlState::Checked
    {
        c.state = ControlState::Pressed;
    }
}

/// The press on `bar` is over: no button looks pressed.
pub(super) fn release_looks(bar: &mut Bar) {
    for c in &mut bar.controls {
        if c.state == ControlState::Pressed {
            c.state = ControlState::Normal;
        }
    }
}
