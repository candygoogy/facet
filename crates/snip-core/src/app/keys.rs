//! Shortcuts: hook, hot keys, routing and what runs.

use super::*;

/// The hook posts to the UI thread without waiting for it. Instant copies also
/// read the sequence number here, without opening or locking the clipboard.
pub(super) fn hook_sink(mb: Mailbox) -> impl Fn(HookEvent) + Send + 'static {
    move |e| mb.send(hook_event(e, snip_output::clipboard_number))
}

pub(super) fn hook_event(e: HookEvent, sequence: impl FnOnce() -> u32) -> Event {
    let instant =
        |window, seen| Event::InstantCapture(InstantRequest::new(window, sequence()), seen);
    match e {
        HookEvent::WindowCapture(hwnd, seen) => instant(Some(hwnd), seen),
        HookEvent::Trigger(Trigger::FullScreenNow, seen) => instant(None, seen),
        HookEvent::Trigger(Trigger::WindowNow, seen) => instant(Some(0), seen),
        HookEvent::Trigger(t, seen) => Event::Trigger(t, Some(seen)),
        HookEvent::ScreenClip(key, t, seen) => Event::ScreenClip(key, t, seen),
        HookEvent::Key(k) => Event::OverlayKey(k),
        HookEvent::Prefix(held) => Event::Prefix(held),
        HookEvent::WindowCopy(seen) => Event::WindowCopy(seen),
    }
}

/// The keyboard hook's two routing switches, as Core uses them (see [`RoutingState`]).
pub(super) trait RouteKeys {
    /// The overlay's keys routed to Core.
    fn set(&self, on: bool);
    /// Only Esc taken (a recording's countdown).
    fn set_escape_only(&self, on: bool);
}

impl RouteKeys for KeyRouting {
    fn set(&self, on: bool) {
        KeyRouting::set(self, on);
    }

    fn set_escape_only(&self, on: bool) {
        KeyRouting::set_escape_only(self, on);
    }
}

/// Where Core last set the hook's routing switches. A new hook starts with both off
/// ([`RoutingState::reset`]), and the Esc-only switch counts as set only once a hook took it,
/// so a hook installed later (during a countdown too) is set again.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct RoutingState {
    /// The overlay's keys.
    pub(super) keys: bool,
    /// Esc only.
    pub(super) escape: bool,
}

impl RoutingState {
    /// The hook went or was replaced: nothing is routed by the new one yet.
    pub(super) fn reset(&mut self) {
        *self = RoutingState::default();
    }

    /// Sets `routing`'s switches to `keys` and `escape` where they changed. Returns true
    /// when the overlay's keys are wanted but there is no hook to route them.
    fn sync(&mut self, routing: Option<&dyn RouteKeys>, keys: bool, escape: bool) -> bool {
        if escape != self.escape
            && let Some(r) = routing
        {
            r.set_escape_only(escape);
            self.escape = escape;
        }
        if keys == self.keys {
            return false;
        }
        self.keys = keys;
        match routing {
            Some(r) => {
                r.set(keys);
                false
            }
            None => keys,
        }
    }
}

/// The key listeners.
#[derive(Default)]
pub(super) struct Keys {
    hook: Option<Arc<Mutex<KeyboardHook>>>,
    /// The hook's switch for the overlay's keys, used without locking the hook.
    pub(super) routing: Option<KeyRouting>,
    watchdog: Option<Watchdog>,
    /// The bindings the hook is installed for; none when it is not (a hook that could not
    /// be installed is tried again at the next change of keys).
    pub(super) hooked: Bindings,
    /// The registered hotkeys, each on its own, so one can change without the others.
    hotkeys: Vec<HotKey>,
}

impl Keys {
    /// Drops the hook, its watchdog first: the watchdog holds the hook.
    fn drop_hook(&mut self) {
        self.watchdog = None;
        self.routing = None;
        self.hook = None;
        self.hooked = Vec::new();
    }

    /// The shortcuts that could not be registered because another program holds them.
    fn failed(&self) -> Vec<Shortcut> {
        self.hotkeys
            .iter()
            .filter(|h| h.held.is_none())
            .map(|h| h.shortcut)
            .collect()
    }
}

impl Drop for Keys {
    fn drop(&mut self) {
        self.drop_hook();
        self.hotkeys.clear();
    }
}

/// One registered hotkey (`RegisterHotKey`): a user's extra key.
struct HotKey {
    shortcut: Shortcut,
    trigger: Trigger,
    /// The registration; `None` when another program holds the key.
    held: Option<HotKeys>,
}

impl App {
    /// Registers again each hotkey another program held when it was last tried, so a key
    /// works once that program has let it go, its binding unchanged. Runs on
    /// `SettingsChanged` and on each Status request; it costs one
    /// `RegisterHotKey` per failed key, nothing when none failed. Not while paused, during
    /// a capture (its keys wait for its end) or until first run is done.
    pub(crate) fn retry_failed_keys(&mut self) {
        if !self.use_keys
            || self.paused
            || !self.first_run_done
            || self.capture_in_progress()
            || self.keys.failed().is_empty()
        {
            return;
        }
        for i in 0..self.keys.hotkeys.len() {
            let h = &self.keys.hotkeys[i];
            if h.held.is_some() {
                continue;
            }
            let (shortcut, trigger) = (h.shortcut, h.trigger);
            self.key_registrations += 1;
            let mb = self.mailbox.clone();
            let binding = vec![(shortcut, trigger)];
            let held = HotKeys::register(binding, move |t| mb.send(Event::Trigger(t, None))).ok();
            if held.is_some() {
                info!("hotkey {shortcut} is free now and registered");
            }
            self.keys.hotkeys[i].held = held;
        }
        self.applied.failed_shortcuts = self.keys.failed();
    }

    /// `snip screenclip on|off`: writes `[shortcuts] always_win_shift_s` and applies it
    /// (through [`App::apply`]). Applied also when the file already said so, since
    /// the user asked; not when the file could not be written.
    pub(super) fn set_always(&mut self, on: bool) {
        let was = self.settings.shortcuts.always_win_shift_s;
        if was != on {
            let value = if on { "true" } else { "false" };
            self.write_setting("shortcuts", "always_win_shift_s", value, move |s| {
                s.shortcuts.always_win_shift_s == on
            });
            self.reload_settings();
        } else if self.first_run_done {
            let status = self.system.borrow_mut().screenclip(on);
            self.show_user_step(status);
        }
    }

    /// Has the hook route the overlay's keys to it while an overlay without the focus is
    /// open, and routes Esc only during a recording countdown or a pending game foreground
    /// acquisition.
    pub(super) fn sync_key_routing(&mut self) {
        // During a recording's countdown or a pending game foreground acquisition, the hook
        // takes Esc only so Esc never reaches the game before ownership arrives.
        let escape_only = self.recorder.counting_down()
            || self
                .overlay
                .as_ref()
                .is_some_and(Overlay::wants_hook_escape);
        let wanted = self
            .overlay
            .as_ref()
            .and_then(Overlay::activation)
            .is_some_and(|a| a == Activation::Unfocused);
        // No hook (paused, or every key left to Windows, with the overlay or countdown
        // started another way): one with no keys of its own routes Esc and the overlay's
        // keys all the same, as the countdown and the overlay promise. It stays until the
        // keys are installed again.
        if (wanted || escape_only) && self.keys.routing.is_none() && self.use_keys {
            info!("keyboard hook: one for routing only");
            self.hook_with(Vec::new());
        }
        // The pin setting can change without reinstalling the hook.
        if wanted && let Some(r) = &self.keys.routing {
            r.set_pins(self.settings.screenshots.pins);
        }
        #[cfg(test)]
        let routing: Option<&dyn RouteKeys> = self
            .routing_probe
            .as_deref()
            .map(|r| r as &dyn RouteKeys)
            .or_else(|| self.keys.routing.as_ref().map(|r| r as &dyn RouteKeys));
        #[cfg(not(test))]
        let routing = self.keys.routing.as_ref().map(|r| r as &dyn RouteKeys);
        if self.routing.sync(routing, wanted, escape_only) {
            warn!("overlay without the focus, but no keyboard hook: no keys");
        }
        // Ctrl+arrows and Ctrl+A are the overlay's only while those modes run (each a store
        // of one flag, read by the hook at its next key).
        if let Some(r) = &self.keys.routing {
            r.set_keyboard_selection(
                wanted
                    && self
                        .overlay
                        .as_ref()
                        .is_some_and(Overlay::keyboard_selecting),
            );
            r.set_text_selection(
                wanted && self.overlay.as_ref().is_some_and(Overlay::text_selecting),
            );
        }
    }

    /// Whether the keyboard hook is installed and alive. None is while Core is paused, or
    /// when no binding needs it.
    pub(crate) fn hook_alive(&self) -> bool {
        self.keys
            .hook
            .as_ref()
            .is_some_and(|h| h.lock().unwrap_or_else(PoisonError::into_inner).is_alive())
    }

    /// Where the "Always use this tool for Win+Shift+S" switch stands, against what the
    /// settings ask for: the step it names leads to that state.
    pub(crate) fn always_status(&self) -> AlwaysStatus {
        let wanted = self.settings.shortcuts.always_win_shift_s;
        screenclip::status_toward(self.system.borrow().store.as_ref(), wanted)
    }

    /// Makes the keys match the settings: the keyboard hook installed again only when its
    /// bindings changed, and each hotkey registered again only when its own binding did.
    /// Nothing while paused, without keys, or until first run is done.
    pub(super) fn install_keys(&mut self) {
        if !self.use_keys || self.paused || !self.first_run_done {
            return;
        }
        let (hooked, registered) = key_bindings(
            &self.settings.shortcuts,
            self.settings.text.enabled,
            self.settings.recording.enabled,
            self.settings.screenshots.pins,
        );
        if hooked != self.keys.hooked {
            // Release extras moving to the hook before its thread tries to
            // register them for an administrator window already in front.
            self.keys
                .hotkeys
                .retain(|h| registered.contains(&(h.shortcut, h.trigger)));
            self.install_hook(hooked);
            // A new hook starts with routing off (Esc-only too): set it again if an overlay
            // or a countdown needs it.
            self.routing.reset();
            self.sync_key_routing();
        }
        self.register_hotkeys(registered);
        self.applied.failed_shortcuts = self.keys.failed();
    }

    /// Replaces the keyboard hook with one for `hooked`; none when it is empty.
    fn install_hook(&mut self, hooked: Bindings) {
        self.keys.drop_hook();
        self.drop_warm(DropReason::Unused);
        if hooked.is_empty() {
            return;
        }
        self.hook_with(hooked);
    }

    /// Installs a keyboard hook for `hooked` (none: routing only) and its watchdog.
    fn hook_with(&mut self, hooked: Bindings) {
        self.key_registrations += 1;
        match KeyboardHook::install_with_delay(
            hooked.clone(),
            Arc::clone(&self.delay_pending),
            hook_sink(self.mailbox.clone()),
        ) {
            Ok(hook) => {
                self.keys.hooked = hooked;
                let routing = hook.key_routing();
                routing.refresh_window_key();
                self.keys.routing = Some(routing);
                let hook = Arc::new(Mutex::new(hook));
                let watched = Arc::clone(&hook);
                self.keys.watchdog = Some(Watchdog::start(Arc::clone(&hook), move || {
                    let alive = watched
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .is_alive();
                    info!(alive, "keyboard hook re-installed");
                }));
                self.keys.hook = Some(hook);
            }
            Err(e) => error!("keyboard hook: cannot install: {e}"),
        }
    }

    /// Makes the registered hotkeys `wanted`: a binding already there stays as it is (also
    /// one another program holds); the ones no longer wanted are let go first, so a key
    /// moved to another binding is free; then the new ones are registered, each on its own.
    /// A combination another program holds is left out and logged.
    fn register_hotkeys(&mut self, wanted: Bindings) {
        let (mut kept, gone): (Vec<HotKey>, Vec<HotKey>) = std::mem::take(&mut self.keys.hotkeys)
            .into_iter()
            .partition(|h| wanted.contains(&(h.shortcut, h.trigger)));
        drop(gone);
        let mut hotkeys = Vec::with_capacity(wanted.len());
        for (shortcut, trigger) in wanted {
            let same = |h: &HotKey| h.shortcut == shortcut && h.trigger == trigger;
            if let Some(i) = kept.iter().position(same) {
                hotkeys.push(kept.swap_remove(i));
                continue;
            }
            self.key_registrations += 1;
            let mb = self.mailbox.clone();
            let binding = vec![(shortcut, trigger)];
            let held = HotKeys::register(binding, move |t| mb.send(Event::Trigger(t, None))).ok();
            if held.is_none() {
                warn!("hotkey {shortcut} is taken by another program");
            }
            hotkeys.push(HotKey {
                shortcut,
                trigger,
                held,
            });
        }
        self.keys.hotkeys = hotkeys;
    }
}

/// Which of the overlay's remembered choices differ from the settings file's: the mode,
/// then the Quick markup switch.
pub(super) fn changed_choices(s: &Screenshots, mode: ModeName, quick_markup: bool) -> (bool, bool) {
    (s.mode != mode, s.quick_markup != quick_markup)
}

/// Key bindings, each with what it starts.
type Bindings = Vec<(Shortcut, Trigger)>;

/// The bindings for the keyboard hook and for registered hotkeys, in that order.
///
/// Plain PrtScn opens the overlay ([`Trigger::Screenshot`]), as Windows and Snipping Tool
/// do, or with `print_screen_full_screen` on takes the whole screen at once
/// ([`Trigger::FullScreenNow`]); the screenshot key (Win+Shift+S) and the user's extra key
/// open the overlay, also when the extra key is on PrtScn with modifiers.
///
/// The Text extractor's key (Win+Shift+T) is taken only with text recognition on (`text`,
/// `[text] enabled`) and its own takeover switch: otherwise Windows and other programs get
/// it.
///
/// The colour picker's key (Win+Shift+C) is taken with its own takeover switch, as the
/// Text extractor's.
///
/// The key of "Pin from clipboard" has no default: it is taken only once the user sets one,
/// with its own takeover switch (off by default), and only while Pin to screen is on
/// (`pins`, `[screenshots] pins`).
///
/// The recording keys (Win+Shift+R with its takeover switch, and the extra recording key)
/// are bound only while recording is on (`record`, `recording.enabled`):
/// otherwise Windows keeps Win+Shift+R, and no failed shortcut names the hidden recording
/// rows. A change made during a recording waits for its end, as every setting does, so the
/// key that stops it stays bound until then.
///
/// Every binding on PrtScn goes to the hook, plain PrtScn included: a hotkey on
/// `VK_SNAPSHOT` with no modifiers fired for Alt+PrtScn and Win+PrtScn too, and a fired
/// hotkey keeps the key from Windows. The hook's [`snip_win::KeyMachine`] matches the
/// modifiers held at the key-down exactly and passes unbound combinations on to
/// Windows and other apps.
pub(super) fn key_bindings(
    s: &snip_settings::Shortcuts,
    text: bool,
    record: bool,
    pins: bool,
) -> (Bindings, Bindings) {
    let mut hooked = Vec::new();
    if s.take_screenshot_key {
        hooked.push((s.screenshot, Trigger::Screenshot));
    }
    if s.take_record_key && record {
        hooked.push((s.record, Trigger::Record));
    }
    if s.take_text_key && text {
        hooked.push((s.text_extractor, Trigger::TextExtractor));
    }
    if s.take_picker_key {
        hooked.push((s.color_picker, Trigger::ColorPicker));
    }
    if let Some(key) = s.pin_clipboard.filter(|_| s.take_pin_clipboard_key && pins) {
        hooked.push((key, Trigger::PinClipboard));
    }
    if s.take_print_screen {
        let prt_scn = Shortcut {
            ctrl: false,
            alt: false,
            shift: false,
            win: false,
            key: snip_settings::Key::PrintScreen,
        };
        let trigger = if s.print_screen_full_screen {
            Trigger::FullScreenNow
        } else {
            Trigger::Screenshot
        };
        hooked.push((prt_scn, trigger));
    }
    let mut registered = Vec::new();
    let extra_record = s.extra_record.filter(|_| record);
    for (k, t) in [
        (s.extra_screenshot, Trigger::Screenshot),
        (extra_record, Trigger::Record),
    ] {
        match k {
            Some(k) if k.key == snip_settings::Key::PrintScreen => hooked.push((k, t)),
            // Over an administrator window a permanent registration would
            // otherwise pre-empt the earlier binding on the keyboard thread.
            Some(k) if hooked.iter().any(|(s, _)| *s == k) => {}
            Some(k) => registered.push((k, t)),
            None => {}
        }
    }
    // The hook takes the first match. An extra shortcut saved before window
    // capture was added must keep its action on Alt+PrtScn.
    if s.take_window_key {
        let alt_prt_scn = Shortcut {
            ctrl: false,
            alt: true,
            shift: false,
            win: false,
            key: snip_settings::Key::PrintScreen,
        };
        hooked.push((alt_prt_scn, Trigger::WindowNow));
    }
    (hooked, registered)
}
