//! The tray icon, its menu and pausing.

use super::*;

/// The notification-area icon as Core sees it: it exists while it is in the App, and
/// leaves with it ([`snip_win::Tray`] in the product).
pub trait TrayIcon {
    /// The shortcuts were paused or resumed.
    fn set_paused(&mut self, paused: bool);
}

impl TrayIcon for Tray {
    fn set_paused(&mut self, paused: bool) {
        Tray::set_paused(self, paused);
    }
}

pub(super) fn menu_capture(command: TrayCommand, can_record: bool) -> bool {
    matches!(command, TrayCommand::New | TrayCommand::TextExtractor)
        || (command == TrayCommand::Record && can_record)
}

impl App {
    /// Makes the tray icon match `general.tray_icon`: made when it is on and there is none,
    /// removed when it is off. A failure is logged; the icon is then missing until the
    /// switch changes again.
    pub(super) fn sync_tray(&mut self) {
        if !self.settings.general.tray_icon {
            if self.tray.take().is_some() {
                info!("tray: icon removed");
            }
            return;
        }
        if self.tray.is_some() {
            return;
        }
        let mb = self.mailbox.clone();
        let made = (self.tray_factory)(
            self.paused,
            Box::new(move |command| mb.send(Event::Tray(command))),
        );
        match made {
            Ok(icon) => {
                info!("tray: listening for the taskbar");
                self.tray = Some(icon);
                self.prepare_tray_menu();
            }
            Err(e) => warn!("tray: cannot add the icon: {e}"),
        }
    }

    /// Makes the tray menu's window ahead of its first opening, while there is a tray
    /// icon and a renderer, so it opens at once. A failure only loses the head start.
    pub(super) fn prepare_tray_menu(&mut self) {
        if self.tray.is_none() {
            return;
        }
        let Some(overlay) = self.overlay.as_ref() else {
            return;
        };
        let t = Instant::now();
        match TrayMenuWindow::prepare(&overlay.renderer(), &self.tray_menu_slot, &self.settings) {
            Ok(()) => info!(ms = ms_since(t), "tray menu: window made"),
            Err(e) => warn!("tray menu: cannot prepare its window: {e}"),
        }
    }

    /// Opens snip's menu for a right click at `at` on the tray icon at `icon`.
    fn open_tray_menu(&mut self, at: Point, icon: Option<Rect>) {
        // A menu still showing leaves under the new one ([`TrayMenuWindow::over`]).
        let old = self.tray_menu.take();
        let Some(overlay) = self.overlay.as_mut() else {
            return;
        };
        if let Err(e) = overlay.device() {
            warn!("tray menu: the renderer is lost: {e}");
            return;
        }
        let mb = self.mailbox.clone();
        let mut content = crate::tray_menu::menu_content(&self.settings, self.paused);
        // The pin rows only while Pin to screen is on; Pin from clipboard only while the
        // clipboard holds a picture, asked as the menu opens.
        if self.settings.screenshots.pins {
            content.pin_clipboard = snip_win::clipboard_has_picture();
            content.pins = self.pins.count();
            content.click_through = self.pins.click_through_count();
            content.restore = self.pins.can_restore();
            content.hidden_pins = self.pins.hidden_count();
        }
        let opened = TrayMenuWindow::open(
            &overlay.renderer(),
            &self.tray_menu_slot,
            at,
            icon,
            content,
            move |item, _| {
                fn call(mb: &Mailbox, f: impl FnOnce(&mut App) + Send + 'static) {
                    mb.send(Event::Call(Box::new(f)));
                }
                let command = match item {
                    TrayItem::Shortcuts => TrayCommand::PauseToggle,
                    TrayItem::NewScreenshot => TrayCommand::New,
                    TrayItem::NewRecording => TrayCommand::Record,
                    TrayItem::TextExtractor => TrayCommand::TextExtractor,
                    TrayItem::OpenFacet => TrayCommand::Home,
                    TrayItem::Settings => TrayCommand::Settings,
                    TrayItem::Quit => TrayCommand::Quit,
                    TrayItem::ClosePins => return call(&mb, App::close_all_pins),
                    TrayItem::EndClickThrough => {
                        return call(&mb, |app| {
                            app.pins.end_click_through();
                        });
                    }
                    TrayItem::RestorePin => return call(&mb, App::restore_pin),
                    TrayItem::PinClipboard => {
                        return call(&mb, |app| {
                            app.pin_clipboard();
                        });
                    }
                    TrayItem::HidePins => return call(&mb, App::hide_pins),
                    TrayItem::ShowPins => return call(&mb, App::show_pins),
                    // The pin menu's rows: never in the tray menu.
                    _ => return,
                };
                mb.send(Event::TrayMenu(command));
            },
        );
        match opened {
            Ok(menu) => {
                if let Some(old) = old {
                    menu.over(old);
                }
                self.tray_menu = Some(menu);
                // Open Facet and Settings are a click away: the windows helper starts now
                // if it does not run, so it is ready by then (it leaves by itself if not).
                self.open_ui(UiWindow::Warm);
                self.ui_warmed = true;
            }
            Err(e) => warn!("tray menu: cannot open: {e}"),
        }
    }

    /// A capture picked in the tray menu: the menu (hidden as the row was picked) and a
    /// toast still showing go, and the compositor shows the desktop without them before the
    /// freeze, as [`Overlay::end_exit`] does for the overlay; Desktop Duplication returns the
    /// desktop as last composed, which would still hold the menu.
    /// Keys never come this way, so their path waits for no composition.
    pub(super) fn clear_for_menu_capture(&mut self) {
        self.tray_menu = None;
        self.waiting.interrupt_warning();
        self.toast = None;
        self.waiting.toast = None;
        // SAFETY: plain call. On failure the freeze may only show the menu's last frame.
        let _ = unsafe { DwmFlush() };
    }

    /// A click or a menu choice of the tray icon. Each does what the command line or the
    /// pipe's request of the same meaning does.
    pub(super) fn on_tray(&mut self, command: TrayCommand) {
        match command {
            TrayCommand::New => self.on_command(Command::Capture {
                mode: None,
                delay: None,
            }),
            TrayCommand::Record => self.on_command(Command::Record { mode: None }),
            TrayCommand::TextExtractor => {
                self.open_text_extractor();
            }
            TrayCommand::PauseToggle => self.set_paused(!self.paused),
            TrayCommand::Home => self.on_command(Command::Window(UiWindow::Home)),
            TrayCommand::Settings => self.on_command(Command::Window(UiWindow::Settings)),
            TrayCommand::Quit => self.on_command(Command::Quit),
            TrayCommand::Menu { at, icon } => self.open_tray_menu(at, icon),
        }
    }

    pub(super) fn set_paused(&mut self, paused: bool) {
        if self.paused == paused {
            return;
        }
        self.paused = paused;
        self.pause_chosen |= !self.settings_read;
        info!(paused, "pause");
        // Remembered in the settings file (`[general] paused`), so it outlasts a restart.
        self.remember(|s| s.general.paused = paused);
        // Not while it cannot be read: its first good reading writes it.
        if self.settings_read {
            self.write_paused();
        }
        if let Some(tray) = self.tray.as_mut() {
            tray.set_paused(paused);
        }
        if let Some(menu) = &self.tray_menu {
            menu.set_paused(paused);
        }
        if paused {
            self.keys = Keys::default();
            self.drop_warm(DropReason::Unused);
            self.routing.reset();
            self.applied.failed_shortcuts.clear();
        } else {
            self.install_keys();
        }
        self.apply_system();
        self.sync_clipboard_listener();
    }

    /// Writes the pause into the settings file (`[general] paused`).
    pub(super) fn write_paused(&self) {
        let paused = self.paused;
        self.write_setting(
            "general",
            "paused",
            if paused { "true" } else { "false" },
            move |s| s.general.paused == paused,
        );
    }
}
