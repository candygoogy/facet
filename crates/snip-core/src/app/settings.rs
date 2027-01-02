//! Reading, applying, remembering and writing settings; what is said when that fails.

use super::*;

/// Maximum write-generation re-read loops if Core writes again mid-reload.
pub(crate) const SETTINGS_GEN_RETRIES: u8 = 4;

/// Flushes pending Core writes and reads + parses the settings file off Core's UI thread.
#[derive(Clone)]
pub(crate) struct SettingsReloader {
    pub(super) path: PathBuf,
    pub(super) flusher: snip_settings::Flusher,
    pub(super) write_gen: Arc<AtomicU64>,
    pub(super) looks: Arc<AtomicU64>,
}

/// One look at the settings file.
pub(crate) struct SettingsLook {
    /// How many settings Core had written when it began.
    pub(super) write_gen: u64,
    /// Its number among all looks, whoever takes them: an older one that comes back late,
    /// failed or not, is not used ([`App::is_newest_look`]).
    pub(super) order: u64,
    pub(super) found: SettingsFound,
}

pub(super) enum SettingsFound {
    Good(Box<SettingsRead>, Arc<str>),
    /// There is no file.
    Missing,
    /// It is there, or may be, and cannot be read or is no settings file.
    Failed,
}

impl SettingsFound {
    fn error(e: &std::io::Error) -> SettingsFound {
        if e.kind() == std::io::ErrorKind::NotFound {
            SettingsFound::Missing
        } else {
            SettingsFound::Failed
        }
    }
}

impl SettingsReloader {
    /// Waits for pending Core writes (in steps of [`SETTINGS_FLUSH_WAIT`]), then reads and parses
    /// `settings.toml` with retries on transient I/O errors. The look tells Core's UI thread
    /// whether a later `write_setting` or a later look overtook it. A watcher skips a
    /// read when stopped or when only a neighbouring file changed.
    pub(super) fn load(
        &self,
        mut watching: Option<(&AtomicBool, &mut Seen)>,
    ) -> Option<SettingsLook> {
        let stop = watching.as_ref().map(|(stop, _)| *stop);
        let mut gen_tries = 0u8;
        let mut io_retries = 0u8;
        loop {
            if stop.is_some_and(|s| s.load(Ordering::Acquire)) {
                return None;
            }
            let write_gen = self.write_gen.load(Ordering::Acquire);
            let order = self.looks.fetch_add(1, Ordering::AcqRel);
            // A slow disk holds the reload back, never drops it: it waits on, looking
            // at `stop` (Core's exit) between waits.
            if !self.flusher.flush_within(SETTINGS_FLUSH_WAIT) {
                warn!("settings: still waiting for pending writes before reload");
                continue;
            }
            let read = std::fs::read_to_string(&self.path).map(Arc::<str>::from);
            if let Some((_, seen)) = &mut watching
                && self.write_gen.load(Ordering::Acquire) == write_gen
                && seen.unchanged(order, write_gen, &read)
            {
                return None;
            }
            let found = match &read {
                Ok(text) => match snip_settings::read(text) {
                    Ok(reading) => {
                        if self.write_gen.load(Ordering::Acquire) != write_gen
                            && gen_tries < SETTINGS_GEN_RETRIES
                        {
                            gen_tries += 1;
                            continue;
                        }
                        SettingsFound::Good(Box::new(reading), Arc::clone(text))
                    }
                    Err(e) => {
                        warn!(
                            problem = settings_problem(&e),
                            "settings: the last good settings stay"
                        );
                        SettingsFound::Failed
                    }
                },
                Err(e) => {
                    warn!("settings: cannot read the file ({e}); the last good settings stay");
                    if io_retries < SETTINGS_RETRIES
                        && e.kind() != std::io::ErrorKind::NotFound
                        && !stop.is_some_and(|s| s.load(Ordering::Acquire))
                    {
                        io_retries += 1;
                        if let Some(stop) = stop {
                            crate::watch::wait_for_retry(stop, SETTINGS_RETRY_GAP);
                        } else {
                            std::thread::sleep(SETTINGS_RETRY_GAP);
                        }
                        continue;
                    }
                    SettingsFound::error(e)
                }
            };
            if let Some((_, seen)) = watching {
                seen.remember(order, write_gen, read);
            }
            return Some(SettingsLook {
                write_gen,
                order,
                found,
            });
        }
    }
}

macro_rules! remember_setting {
    ($app:expr, $section:ident.$key:ident, $value:expr $(, $after:block)?) => {{
        let value = $value;
        $app.remember(|s| s.$section.$key = value);
        $($after)?
        $app.write_setting(stringify!($section), stringify!($key), value.to_string(), move |s| {
            s.$section.$key == value
        });
    }};
}

impl App {
    /// Reads the settings file again and applies it, on this thread, by the path the folder
    /// watcher and snip-ui's `SettingsChanged` take off it ([`SettingsReloader::load`], then
    /// [`App::apply_reloaded_settings`]). On any error (half-written, garbage, locked, gone)
    /// the last good settings stay; a file that cannot be opened is tried again a few times.
    pub fn on_settings_file_changed(&mut self) {
        if let Some(look) = self.settings_reloader().load(None) {
            self.apply_reloaded_settings(look);
        }
    }

    /// Whether first run is done: until it is, Core takes no key and changes
    /// no Windows setting.
    pub fn first_run_done(&self) -> bool {
        self.first_run_done
    }

    /// A tool was chosen since the last look ([`ToolMemory`]): [`TOOL_TIMER`] is set (again)
    /// to write it once the choices stop. Only a cell is read here, after every message.
    pub(super) fn schedule_tool_write(&mut self) {
        let last = self.tools.last_name();
        let written = self.settings.screenshots.last_tool;
        if self.tool_due == Some(last) || (self.tool_due.is_none() && last == written) {
            return;
        }
        self.tool_due = Some(last);
        self.restart_tool_timer();
    }

    pub(super) fn restart_tool_timer(&self) {
        // If it fails, the tool is written as Core ends.
        self.set_timer(TOOL_TIMER, TOOL_WRITE_DELAY);
    }

    /// [`TOOL_TIMER`] fired: the tool last chosen is written, unless the overlay is open or
    /// an editor holds a press (then the timer fires again later).
    pub(super) fn on_tool_timer(&mut self) {
        let busy = self.overlay.as_ref().is_some_and(Overlay::is_open)
            || self.editors.iter().any(Editor::pressed);
        if busy {
            return;
        }
        self.stop_tool_timer();
        self.write_last_tool();
    }

    pub(super) fn stop_tool_timer(&mut self) {
        self.kill_timer(TOOL_TIMER);
        self.tool_due = None;
    }

    /// Writes the tool last chosen into the settings file (`last_tool`) if it changed.
    pub(super) fn write_last_tool(&mut self) {
        if let Some(edit) = self.frame_memory.take_edit() {
            // Frame is kept outside Settings. The atomic writer compares the
            // entire parsed table with the requested edit before publishing.
            self.settings_writer.write(edit, |_| true);
            self.settings_write_gen.fetch_add(1, Ordering::AcqRel);
        }
        let last = self.tools.last_name();
        if last == self.settings.screenshots.last_tool {
            return;
        }
        self.remember(|s| s.screenshots.last_tool = last);
        self.tool_said.1 = Some(last);
        let value = format!("\"{}\"", last.as_str());
        self.write_setting("screenshots", "last_tool", value, move |s| {
            s.screenshots.last_tool == last
        });
    }

    pub(super) fn settings_reloader(&self) -> SettingsReloader {
        SettingsReloader {
            path: self.settings_path.clone(),
            flusher: self.settings_writer.flusher(),
            write_gen: Arc::clone(&self.settings_write_gen),
            looks: Arc::clone(&self.settings_looks),
        }
    }

    pub(super) fn persist_overlay_choices(
        &mut self,
        choices: Option<(ModeName, bool)>,
        copy_on_click: Option<bool>,
        extractor: Option<ExtractorOptions>,
        record_sound: Option<AudioChanges>,
        magnifier_hint: Option<u8>,
        zones_hint: Option<u8>,
    ) {
        if let Some((area, quick_markup)) = choices {
            self.remembered = Some((mode_from_name(area), quick_markup));
            self.write_choices(area, quick_markup);
        }
        if let Some(on) = copy_on_click {
            self.remember_copy_on_click(on);
        }
        if let Some(options) = extractor {
            self.remember_extractor(options);
        }
        if let Some(sound) = record_sound {
            self.remember_record_sound(sound);
        }
        if let Some(times) = magnifier_hint {
            self.remember_magnifier_hint(times);
        }
        if let Some(times) = zones_hint {
            self.remember_zones_hint(times);
        }
    }

    /// Writes the overlay's mode and Quick markup switch into the settings file (`mode`,
    /// `quick_markup`) when they changed, so they outlast a restart, as Snipping Tool's do.
    pub(super) fn write_choices(&mut self, area: ModeName, quick_markup: bool) {
        let (mode_changed, quick_changed) =
            changed_choices(&self.settings.screenshots, area, quick_markup);
        if mode_changed {
            self.remember(|s| s.screenshots.mode = area);
            let value = format!("\"{}\"", area.as_str());
            self.write_setting("screenshots", "mode", value, move |s| {
                s.screenshots.mode == area
            });
        }
        if quick_changed {
            remember_setting!(self, screenshots.quick_markup, quick_markup);
        }
    }

    pub(super) fn remember_copy_on_click(&mut self, on: bool) {
        remember_setting!(self, screenshots.picker_copy_on_click, on, {
            let format = self.settings.screenshots.picker_copy_format;
            for e in &self.editors {
                e.set_picker_options(on, format);
            }
        });
    }

    /// The Text extractor's switches changed on its bar: each one that did is remembered in
    /// the settings file's `[text]` (`extractor_auto_copy`, `extractor_remove_line_breaks`),
    /// as [`App::remember_copy_on_click`] writes its own.
    fn remember_extractor(&mut self, options: ExtractorOptions) {
        if self.settings.text.extractor_auto_copy != options.auto_copy {
            remember_setting!(self, text.extractor_auto_copy, options.auto_copy);
        }
        if self.settings.text.extractor_remove_line_breaks != options.remove_line_breaks {
            remember_setting!(
                self,
                text.extractor_remove_line_breaks,
                options.remove_line_breaks
            );
        }
    }

    /// Both Settings and the Start bar send only their explicit choices here.
    /// Write even a repeated value to repair a wrong key or retry a refused save.
    pub(crate) fn remember_record_sound(&mut self, audio: AudioChanges) {
        let now = crate::vblank_guard::qpc_now();
        let newer = |choice: &AudioChoice, last| choice.at > last && choice.at <= now;
        if let Some(click) = audio
            .system_sound
            .filter(|c| newer(c, self.system_sound_at))
        {
            self.system_sound_at = click.at;
            remember_setting!(self, recording.system_sound, click.value);
        }
        if let Some(click) = audio.microphone.filter(|c| newer(c, self.microphone_at)) {
            self.microphone_at = click.at;
            remember_setting!(self, recording.microphone, click.value);
        }
    }

    fn remember_magnifier_hint(&mut self, times: u8) {
        if self.settings.screenshots.magnifier_hint_shown != times {
            remember_setting!(self, screenshots.magnifier_hint_shown, times);
        }
    }

    pub(super) fn remember_zones_hint(&mut self, times: u8) {
        if self.settings.screenshots.zones_hint_shown != times {
            remember_setting!(self, screenshots.zones_hint_shown, times);
        }
    }

    pub(super) fn remember_pin_hint(&mut self, times: u8) {
        if self.settings.screenshots.pin_hint_shown != times {
            remember_setting!(self, screenshots.pin_hint_shown, times);
        }
    }

    /// Makes `set`, a choice Core remembers itself (the overlay's mode, the last tool...), in
    /// the settings in use, and in the settings that wait for the capture's end, which were
    /// read before the choice: the file gets it too ([`App::write_setting`]).
    pub(super) fn remember(&mut self, set: impl Fn(&mut Settings)) {
        set(&mut self.settings);
        if let Some(waiting) = self.deferred.as_mut() {
            set(waiting);
        }
    }

    /// Writes `key = value` into the settings file's `[section]`, that one line, so the
    /// user's other lines and comments stay; only if the file then reads back with `ok`.
    /// The shared atomic writer does it on the settings writer's thread: this returns at
    /// once (a failure is logged there); a reload or Core's end waits for it.
    pub(super) fn write_setting(
        &self,
        section: &'static str,
        key: &'static str,
        value: impl Into<String>,
        ok: impl Fn(&Settings) -> bool + Send + 'static,
    ) {
        let edit = snip_settings::Edit::Set {
            section,
            key,
            value: value.into(),
        };
        self.settings_writer.write(edit, ok);
        self.settings_write_gen.fetch_add(1, Ordering::AcqRel);
    }

    /// [`App::apply_reloaded_settings`] for the pipe, whose `Ok` means applied: false, with
    /// nothing done, when Core wrote a setting after `loaded` was read (read it again).
    pub(crate) fn apply_current_settings(&mut self, look: SettingsLook) -> bool {
        if matches!(look.found, SettingsFound::Good(..))
            && look.write_gen != self.settings_write_gen.load(Ordering::Acquire)
        {
            return false;
        }
        self.apply_reloaded_settings(look);
        true
    }

    /// During an overlay a file change may be deferred. Show neither switch as
    /// settled until the two sources agree.
    pub(crate) fn recording_audio(&self) -> Option<snip_ipc::RecordingAudio> {
        let audio = |s: &Settings| snip_ipc::RecordingAudio {
            microphone: s.recording.microphone,
            system_sound: s.recording.system_sound,
        };
        let live = audio(&self.settings);
        self.deferred
            .as_ref()
            .is_none_or(|s| audio(s) == live)
            .then_some(live)
    }

    /// Whether no look begun after the one numbered `order` was used: what an older one
    /// found is out of date.
    pub(super) fn is_newest_look(&self, order: u64) -> bool {
        order >= self.settings_look
    }

    /// Apply the off-thread read or request a fresh one if a local write overtook it.
    pub(crate) fn apply_reloaded_settings(&mut self, look: SettingsLook) {
        if !self.is_newest_look(look.order) {
            info!("settings: an older look at the file came late; not used");
            self.retry_failed_keys();
            return;
        }
        self.settings_look = look.order;
        self.settings_retries = 0;
        match look.found {
            SettingsFound::Good(..)
                if look.write_gen != self.settings_write_gen.load(Ordering::Acquire) =>
            {
                if !self.settings_reload_pending {
                    self.settings_reload_pending =
                        self.read_settings_off_thread(Event::SettingsLoaded);
                }
            }
            SettingsFound::Good(new, text) => {
                self.apply_reading(*new, text);
                // Leave a fresh look for outstanding changes or failed
                // shortcuts. A local write also changes the generation.
                if self.deferred.is_none()
                    && self.applied.failed_shortcuts.is_empty()
                    && self.wrong_told.is_empty()
                    && !self.not_saved_told
                    && let Some(watcher) = &self.watcher
                {
                    watcher
                        .seen
                        .applied(look.order, look.write_gen, &self.settings_text);
                }
            }
            // The broken file was taken away: as with no file from the start.
            SettingsFound::Missing if self.settings_unreadable => {
                self.apply_reading(SettingsRead::default(), Arc::default());
            }
            SettingsFound::Missing => {
                self.open_with.apply(Some(false));
                self.settings.general.open_with = false;
                if let Some(waiting) = self.deferred.as_mut() {
                    waiting.general.open_with = false;
                }
            }
            SettingsFound::Failed => self.settings_failed(),
        }
        self.retry_failed_keys();
    }

    /// Reads the settings file on a thread of its own; it comes back as `event`. Whether the
    /// thread started.
    pub(super) fn read_settings_off_thread(&self, event: fn(SettingsLook) -> Event) -> bool {
        let reloader = self.settings_reloader();
        let mb = self.mailbox.clone();
        std::thread::Builder::new()
            .name("snip-settings-reload".into())
            .spawn(move || {
                if let Some(look) = reloader.load(None) {
                    mb.send(event(look));
                }
            })
            .is_ok()
    }

    /// The settings file is there and could not be read. An editor may be writing it, so it
    /// is read once more a second after the last such read, and the user hears of it only
    /// if it still cannot be ([`App::tell_unreadable`]). Nothing more once they were told.
    fn settings_failed(&mut self) {
        self.open_with.apply(None);
        if self.unreadable_told {
            return;
        }
        self.settings_failing = true;
        if !self.set_timer(SETTINGS_TIMER, SETTINGS_SECOND_LOOK) {
            warn!("settings: cannot set the timer to read the file again");
        }
    }

    /// [`SETTINGS_TIMER`] ran out: the second look, off this thread.
    pub(super) fn on_settings_timer(&mut self) {
        self.kill_timer(SETTINGS_TIMER);
        if !self.read_settings_off_thread(Event::SettingsRechecked) {
            warn!("settings: cannot start the thread that reads the file again");
        }
    }

    pub(super) fn reload_settings(&mut self) {
        // Core's own choices still on their way would read back as undone.
        self.settings_writer.flush();
        let order = self.settings_looks.fetch_add(1, Ordering::AcqRel);
        let text = match std::fs::read_to_string(&self.settings_path) {
            Ok(text) => text,
            Err(e) => {
                warn!("settings: cannot read the file ({e}); the last good settings stay");
                if matches!(SettingsFound::error(&e), SettingsFound::Missing) {
                    self.apply_reloaded_settings(SettingsLook {
                        write_gen: self.settings_write_gen.load(Ordering::Acquire),
                        order,
                        found: SettingsFound::Missing,
                    });
                } else if self.settings_retries < SETTINGS_RETRIES {
                    self.settings_retries += 1;
                    let mb = self.mailbox.clone();
                    let _ = std::thread::Builder::new()
                        .name("snip-settings-retry".into())
                        .spawn(move || {
                            std::thread::sleep(SETTINGS_RETRY_GAP);
                            mb.send(Event::SettingsRetry);
                        });
                } else if self.settings_unreadable {
                    self.tell_unreadable();
                } else {
                    self.settings_failed();
                }
                return;
            }
        };
        self.settings_look = order;
        match snip_settings::read(&text) {
            Ok(new) => self.apply_reading(new, text.into()),
            Err(e) => {
                warn!(
                    problem = settings_problem(&e),
                    "settings: the last good settings stay"
                );
                self.settings_failed();
            }
        }
    }

    /// The settings file read again: applied ([`App::apply`]), a wrong value left as it is in
    /// use and named to the user once, a choice the file did not take kept
    /// ([`snip_settings::Writer::keeping`]). The first good file after one that could not be
    /// read at the start also brings what waited for it ([`App::apply_now`]).
    fn apply_reading(&mut self, reading: SettingsRead, text: Arc<str>) {
        self.tell_wrong(&reading.wrong);
        self.open_with
            .apply(Some(reading.settings.general.open_with));
        self.keep_reading(reading, text);
    }

    /// Apply the values separately from reporting problems. At startup
    /// the session lock is not yet known, so warnings must wait.
    pub(super) fn keep_reading(&mut self, reading: SettingsRead, text: Arc<str>) {
        self.unreadable_told = false;
        self.not_saved_told = self.not_saved_told && self.settings_text == text;
        self.settings_text = text;
        if std::mem::take(&mut self.settings_failing) {
            self.kill_timer(SETTINGS_TIMER);
        }
        let chosen = std::mem::take(&mut self.pause_chosen);
        if !self.settings_read && !chosen {
            // Not written back: the file is not known to be readable yet.
            self.set_paused(reading.settings.general.paused);
            self.pause_chosen = false;
        }
        self.settings_read = true;
        if chosen {
            // Chosen while the file could not be written.
            self.write_paused();
        }
        self.frame_memory.observe(reading.frame_style());
        let said = reading.last_tool();
        let (before, wrote) = std::mem::replace(&mut self.tool_said, (said, None));
        let edited = said.is_some() && said != before && said != wrote;
        let new = self.settings_writer.keeping(reading, &self.settings);
        let tool = new.screenshots.last_tool;
        if edited || tool != self.settings.screenshots.last_tool {
            // Edited in the file: an older choice still to be written is not.
            self.tools.set_last(tool);
            self.stop_tool_timer();
            if self.frame_memory.dirty {
                self.restart_tool_timer();
            }
            self.remember(|s| s.screenshots.last_tool = tool);
        }
        self.apply(new);
    }

    /// Tells the user which values of the settings file are wrong, once while the same ones
    /// are.
    pub(super) fn tell_wrong(&mut self, wrong: &[String]) {
        if self.wrong_told == wrong {
            return;
        }
        self.wrong_told = wrong.to_vec();
        let Some(first) = wrong.first() else {
            return;
        };
        warn!(keys = ?wrong, "settings: wrong values; they are not used");
        let line = match wrong.len() {
            1 => format!("Check settings.toml: {first} has a wrong value"),
            n => format!(
                "Check settings.toml: {first} and {} more have wrong values",
                n - 1
            ),
        };
        // Leaked once for each line there can be: a key's name and a count.
        let known = self.wrong_lines.iter().copied().find(|l| *l == line);
        let line = known.unwrap_or_else(|| {
            let line: &'static str = Box::leak(line.into_boxed_str());
            self.wrong_lines.push(line);
            line
        });
        self.problem_toast(line);
    }

    /// Tells the user that the settings file cannot be read, once until it can be again.
    pub(super) fn tell_unreadable(&mut self) {
        if !std::mem::replace(&mut self.unreadable_told, true) {
            self.problem_toast(if self.settings_unreadable {
                SETTINGS_UNREADABLE
            } else {
                SETTINGS_STAY
            });
        }
    }

    /// Tells the user that the settings file did not take a choice, once until it changes.
    /// The choice stays in use, and is not written any more: a later edit of the file
    /// counts.
    pub(super) fn tell_not_saved(&mut self) {
        if !std::mem::replace(&mut self.not_saved_told, true) {
            self.held.settings_not_saved = self.locked == Some(true);
            if !self.held.settings_not_saved {
                self.problem_toast(SETTINGS_NOT_SAVED);
            }
        }
    }

    pub(crate) fn open_with_failed(&mut self) {
        if self.open_with.status(false) == snip_ipc::OpenWithState::Failed
            && !self.capture_in_progress()
        {
            self.problem_toast("Couldn’t update Open with. Try again in Settings");
        }
    }

    pub(super) fn problem_toast(&mut self, line: &'static str) {
        let area = self.toast_area();
        self.show_toast(area, ToastSays::Say(snip_render::ToastKind::Problem, line));
    }

    /// Applies `new`, the settings file read again; only what changed is touched. Keys are
    /// registered again only where their binding or switch changed; a key another program
    /// holds is left out and reported, the others apply. While a capture is under way
    /// ([`App::capture_in_progress`]) nothing is touched but `[text] pen_hides_words`: the
    /// settings are kept and applied when it ends, and the report says `deferred`.
    pub(crate) fn apply(&mut self, mut new: Settings) -> Applied {
        // Once done, first run stays done while Core runs: a file written again without the
        // key (by hand, by a test harness) changes nothing.
        if self.first_run_done {
            new.general.first_run_done = true;
        }
        // Pause is Core's own state, written by Pause and Resume: the file's key only says
        // how Core starts, so a file written again without it changes nothing.
        new.general.paused = self.paused;
        // What stays out of copied text changes in the editors at once, also during a
        // recording: a capture has nothing to do with it.
        let pen_hides = new.text.pen_hides_words;
        if self.settings.text.pen_hides_words != pen_hides {
            self.settings.text.pen_hides_words = pen_hides;
            for e in &self.editors {
                e.set_pen_hides(pen_hides);
            }
        }
        if self.capture_in_progress() {
            // Settings the same as in use replace any that waited: the change was undone.
            // The first good file counts whatever it says ([`App::apply_now`]).
            let waits = new != self.settings || self.settings_unreadable;
            self.deferred = waits.then_some(new);
            self.applied.deferred = waits;
            if waits {
                info!("settings: a capture is under way; the changes wait for its end");
            }
            return self.applied.clone();
        }
        self.deferred = None;
        self.applied.deferred = false;
        self.apply_now(new);
        self.applied.clone()
    }

    fn apply_now(&mut self, new: Settings) {
        // The first good file since the start: Windows' settings follow it from now on.
        let first_good = std::mem::take(&mut self.settings_unreadable);
        if first_good {
            info!("settings: the file can be read now");
        } else if new == self.settings {
            return;
        }
        let old = std::mem::replace(&mut self.settings, new);
        // "Done" on the first-run page: the keys and the Windows settings, at once.
        let done_now = !self.first_run_done && self.settings.general.first_run_done;
        if done_now {
            self.first_run_done = true;
            info!("first run done: Facet takes its keys");
        }
        let (a, b) = (&old.screenshots, &self.settings.screenshots);
        if a.mode != b.mode || a.quick_markup != b.quick_markup {
            self.remembered = None;
        }
        self.tools.set_setting(b.start_tool);
        if done_now
            || old.shortcuts != self.settings.shortcuts
            || old.text.enabled != self.settings.text.enabled
            || old.recording.enabled != self.settings.recording.enabled
            || old.screenshots.pins != self.settings.screenshots.pins
        {
            self.install_keys();
        }
        let pins = self.settings.screenshots.pins;
        if old.screenshots.pins != pins {
            // Off: the pins open close, each with its fade.
            if !pins {
                self.close_all_pins();
            }
            for e in &self.editors {
                e.set_pins(pins);
            }
        }
        if old.general.tray_icon != self.settings.general.tray_icon {
            self.sync_tray();
        }
        let auto_copy = self.settings.screenshots.auto_copy_edits;
        if old.screenshots.auto_copy_edits != auto_copy {
            for e in &self.editors {
                e.set_auto_copy(auto_copy);
            }
        }
        let (a, b) = (&old.screenshots, &self.settings.screenshots);
        let format = saving::save_as_format(b);
        if saving::save_as_format(a) != format {
            for e in &self.editors {
                e.set_save_as_format(format);
            }
        }
        let picker = (b.picker_copy_on_click, b.picker_copy_format);
        if (a.picker_copy_on_click, a.picker_copy_format) != picker {
            for e in &self.editors {
                e.set_picker_options(picker.0, picker.1);
            }
        }
        self.start_zones();
        let (a, b) = (&old.shortcuts, &self.settings.shortcuts);
        let always_changed = a.always_win_shift_s != b.always_win_shift_s;
        let system_changed = always_changed
            || a.take_print_screen != b.take_print_screen
            || old.general.start_at_sign_in != self.settings.general.start_at_sign_in
            || old.screenshots.notification != self.settings.screenshots.notification;
        if done_now || system_changed || first_good {
            let always = self.apply_system();
            // The first-run page's offer, left at Yes, asks the user's step as the switch does.
            if always_changed || (done_now && self.settings.shortcuts.always_win_shift_s) {
                self.show_user_step(always);
            }
        }
        self.sync_clipboard_listener();
        // Last, once the keys are in place: a test that waits for this line may press them.
        info!("settings: changes applied");
    }

    /// Starts the workers of Rectangle mode's zones once, at launch or when the setting is
    /// turned on, so no capture pays for their threads, COM or the UI Automation client.
    pub(super) fn start_zones(&mut self) {
        if self.settings.screenshots.rectangle_zones == RectangleZones::Off {
            return;
        }
        let Some(overlay) = self.overlay.as_mut() else {
            return;
        };
        if overlay.has_zone_source() {
            return;
        }
        match snip_capture::ZoneSource::start() {
            Ok(source) => overlay.set_zone_source(Box::new(source)),
            Err(e) => warn!("zones: cannot start the workers: {e}"),
        }
    }

    /// Makes the Windows settings match the settings file and the pause state. Returns where
    /// the "always" switch stands when its registration was touched. Pausing leaves that
    /// registration alone: a link that arrives while paused is dropped like a key. Nothing
    /// until first run is done, nor while the settings file could not be read since the start:
    /// what the user chose is not known.
    pub(super) fn apply_system(&mut self) -> Option<AlwaysStatus> {
        if !self.first_run_done || self.settings_unreadable {
            return None;
        }
        self.system
            .borrow_mut()
            .apply_choices(&self.settings, self.paused)
    }
}

fn settings_problem(error: &snip_settings::SettingsError) -> &'static str {
    match error {
        snip_settings::SettingsError::Syntax { .. } => "syntax",
        snip_settings::SettingsError::Invalid { .. } => "invalid",
    }
}

/// What the user is told when the settings file could not be read at the start.
pub(super) const SETTINGS_UNREADABLE: &str =
    "Facet can\u{2019}t read settings.toml, so automatic saving is off";

/// What the user is told when it stopped being readable while Core runs.
pub(super) const SETTINGS_STAY: &str =
    "Facet can\u{2019}t read settings.toml, so your last settings stay in use";

/// What the user is told when it did not take a choice.
pub(super) const SETTINGS_NOT_SAVED: &str =
    "Facet can\u{2019}t save to settings.toml, so your last choice isn\u{2019}t kept";

/// Last accepted style, independent of whether any editor currently uses it.
/// A delayed echo of our own write cannot overwrite a more recent gesture.
pub(super) struct FrameMemory {
    pub(super) style: snip_settings::frame::Style,
    observed: Option<snip_settings::frame::Style>,
    written: Option<snip_settings::frame::Style>,
    pub(super) dirty: bool,
}

impl FrameMemory {
    pub(super) fn new(observed: Option<snip_settings::frame::Style>) -> Self {
        Self {
            style: observed.unwrap_or_default(),
            observed,
            written: None,
            dirty: false,
        }
    }

    pub(super) fn choose(&mut self, style: snip_settings::frame::Style) -> bool {
        if style == self.style {
            return false;
        }
        self.style = style;
        self.dirty = true;
        true
    }

    fn take_edit(&mut self) -> Option<snip_settings::Edit> {
        if !self.dirty {
            return None;
        }
        let edit = self.style.edit()?;
        self.written = Some(self.style);
        self.dirty = false;
        Some(edit)
    }

    fn observe(&mut self, said: Option<snip_settings::frame::Style>) {
        if let Some(style) = said {
            if Some(style) == self.written {
                self.written = None;
            } else if self.observed != said {
                *self = Self::new(said);
            }
            self.observed = said;
        }
    }
}

#[cfg(test)]
#[test]
fn frame_memory_coalesces_edits_and_respects_a_new_file_choice() {
    use snip_settings::frame::{Look, Style};
    let mut m = FrameMemory::new(None);
    let mut style = Style {
        look: Look::Wallpaper,
        ..Style::default()
    };
    assert!(m.take_edit().is_none());
    assert!(m.choose(style));
    assert!(m.take_edit().is_some());
    let echo = style;
    style.blur = 7;
    assert!(m.choose(style));
    m.observe(Some(echo));
    m.observe(None);
    assert_eq!(m.style, style);
    assert!(m.take_edit().is_some());
    style.blur = 3;
    assert!(m.choose(style));
    m.observe(Some(Style::default()));
    assert_eq!(m.style, Style::default());
    assert!(m.take_edit().is_none());
}

/// What [`settings_at_start`] found.
pub(super) struct AtStart {
    pub(super) baseline: Option<SettingsRead>,
    pub(super) settings: Settings,
    pub(super) first_run_done: bool,
    /// The one the file names, if it does.
    pub(super) last_tool: Option<ToolName>,
    pub(super) file: StartupFile,
}

/// Keep warnings from the latest usable startup reading until the session
/// lock is known. A file can be edited between the first read and the watch.
#[derive(Default)]
pub(super) struct StartupFile {
    /// What we parsed, only if no keys were repaired or written at startup.
    loaded: Option<String>,
    pub(super) wrong: Vec<String>,
    pub(super) unreadable: Option<Unreadable>,
}

impl StartupFile {
    /// We still read again after registering the watch. Only identical
    /// bytes can skip parsing and applying the same settings a second time.
    pub(super) fn take_unchanged(&mut self, reread: &mut Option<Arc<str>>) -> Option<Arc<str>> {
        let loaded = self.loaded.take()?;
        reread.take_if(|text| text.as_ref() == loaded)
    }

    pub(super) fn after_watch(
        &mut self,
        reread: Option<Arc<str>>,
    ) -> Option<(SettingsRead, Arc<str>)> {
        let text = reread?;
        let read = snip_settings::read(&text).ok()?;
        self.wrong.clone_from(&read.wrong);
        self.unreadable = None;
        Some((read, text))
    }
}

/// Why the settings file could not be read at the start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Unreadable {
    /// It is no TOML.
    Broken,
    /// Windows did not give it (locked by another program, for example): it may in a moment.
    Refused,
}

/// The settings in use while the file cannot be read: the defaults, but nothing is written
/// to a folder by itself, as the user may have turned that off.
fn unreadable_settings(why: Unreadable) -> AtStart {
    let mut settings = with_first_run_done(Settings::default());
    settings.screenshots.auto_save = false;
    settings.recording.auto_save = false;
    settings.recording.game_always_save = false;
    AtStart {
        baseline: None,
        settings,
        first_run_done: true,
        last_tool: None,
        file: StartupFile {
            unreadable: Some(why),
            ..StartupFile::default()
        },
    }
}

/// The settings Core starts with, and whether first run is done, from the
/// file at `path` as it is now, before anything writes it; `ran_before` tells whether an
/// earlier run left its logs. A missing file gives the defaults, a wrong value its own
/// default, a file that cannot be read [`unreadable_settings`]. Writes
/// `[general] first_run_done`: false on a fresh install (so a key written before "Done",
/// such as the overlay's mode, does not make the file look like an existing install), true
/// once for an existing install whose file lacks it; never into a file that cannot be read
/// or parsed.
pub(super) fn settings_at_start(path: &Path, ran_before: bool) -> AtStart {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            warn!(
                code = e.raw_os_error(),
                "settings: cannot read file; using the defaults"
            );
            return unreadable_settings(Unreadable::Refused);
        }
    };
    let mut reading = match text.as_deref().map(snip_settings::read) {
        None => SettingsRead::default(),
        Some(Ok(r)) => r,
        Some(Err(e)) => {
            warn!(
                problem = settings_problem(&e),
                "settings: using the defaults"
            );
            return unreadable_settings(Unreadable::Broken);
        }
    };
    let last_tool = reading.last_tool();
    let settings = std::mem::take(&mut reading.settings);
    let wrong = std::mem::take(&mut reading.wrong);
    // The default is false, so true already proves that the file had this
    // key. Only false still needs distinguishing from an absent or bad key.
    let first_run = if settings.general.first_run_done {
        FirstRun::Done
    } else {
        snip_settings::first_run(text.as_deref(), ran_before)
    };
    let loaded = if wrong.is_empty() && matches!(first_run, FirstRun::Done | FirstRun::NotDone) {
        text
    } else {
        None
    };
    let (settings, first_run_done) = match first_run {
        FirstRun::Done => (settings, true),
        FirstRun::NotDone => {
            info!("first run: not done yet; the keys wait for the first-run page");
            (settings, false)
        }
        FirstRun::NoFile => {
            info!("first run: a fresh install; the keys wait for the first-run page");
            let written = write_first_run(path, false);
            (written.unwrap_or(settings), false)
        }
        FirstRun::ExistingInstall => {
            info!("first run: an existing install; first run counts as done");
            let written = write_first_run(path, true);
            (with_first_run_done(written.unwrap_or(settings)), true)
        }
    };
    AtStart {
        baseline: Some(reading),
        settings,
        first_run_done,
        last_tool,
        file: StartupFile {
            loaded,
            wrong,
            unreadable: None,
        },
    }
}

/// `settings` with first run done: the settings in use say so once it is.
fn with_first_run_done(mut settings: Settings) -> Settings {
    settings.general.first_run_done = true;
    settings
}

/// Writes `[general] first_run_done = <done>` into the settings file at `path`, that one
/// line, every other line kept (the shared writer). The settings as written, or `None` (and
/// a log line) when it could not be written.
fn write_first_run(path: &Path, done: bool) -> Option<Settings> {
    let edit = snip_settings::Edit::Set {
        section: "general",
        key: "first_run_done",
        value: if done { "true" } else { "false" }.to_owned(),
    };
    match snip_settings::write_values(path, &[edit], |s| s.general.first_run_done == done) {
        Ok(written) => Some(written),
        Err(e) => {
            warn!("settings: first_run_done not written: {e}");
            None
        }
    }
}
