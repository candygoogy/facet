//! Each group keeps its plain pattern between consecutive cases that need it.
//! Cases that launch a different pattern must release the plain one first.

use std::time::Instant;

use super::{
    CLIPBOARD_LIMIT, Ctx, Proc, drop_saved_files, file, median_p95, pin, sys, wait, wait_idle,
};

pub(super) struct Group<'a> {
    pub ctx: &'a Ctx,
    pub pid: u32,
    name: &'a str,
    emit: &'a mut dyn FnMut(String, Result<(), String>),
    pattern: Option<Proc>,
    stopped: bool,
    pub on_error: fn(&Ctx, u32),
}

pub(super) fn run(
    ctx: &Ctx,
    pid: u32,
    name: &str,
    report: &mut dyn FnMut(String, Result<(), String>),
) -> Result<(), String> {
    use super::{editor, pointer, reading, window, zones};

    let mut g = Group {
        ctx,
        pid,
        name,
        emit: report,
        on_error: file::cleanup,
        pattern: None,
        stopped: false,
    };
    match name {
        "zones" => zones::run(&mut g)?,
        "pointer" => {
            g.name = "pointer in screenshots";
            pointer::run(&mut g);
        }
        "window" => window::run(&mut g),
        "file" => file::run(&mut g),
        "editor" => editor::run(&mut g),
        "pin" => pin::run(&mut g),
        "reading" => reading::run(&mut g),
        _ => unreachable!(),
    }
    Ok(())
}

impl Group<'_> {
    pub fn report(&mut self, name: &str, result: Result<(), String>) {
        (self.emit)(format!("{}, {name}", self.name), result);
    }

    pub fn setup<T>(&mut self, name: &str, result: Result<T, String>) -> Option<T> {
        result
            .map_err(|why| {
                drop_saved_files(self.ctx);
                self.report(name, Err(why));
            })
            .ok()
    }

    pub fn start_plain(&mut self, warm: impl FnOnce() -> Result<(), String>) {
        let setup = self.ctx.start_pattern(&[]).and_then(|pattern| {
            warm()?;
            Ok(pattern)
        });
        self.pattern = self.setup("setup", setup);
        self.stopped = self.pattern.is_none();
    }

    pub fn plain(&mut self, name: &str, run: impl FnOnce() -> Result<(), String>) {
        if self.stopped {
            return;
        }
        if self.pattern.is_none() {
            match self.ctx.start_pattern(&[]) {
                Ok(p) => self.pattern = Some(p),
                Err(why) => {
                    self.report(name, Err(why));
                    self.stopped = true;
                    return;
                }
            }
        }
        self.finish(name, run());
    }

    pub fn own_pattern(&mut self, name: &str, run: impl FnOnce() -> Result<(), String>) {
        if !self.stopped {
            self.pattern = None;
            self.finish(name, run());
        }
    }

    fn finish(&mut self, name: &str, result: Result<(), String>) {
        if result.is_err() {
            (self.on_error)(self.ctx, self.pid);
        }
        self.report(name, result);
        self.stopped = self.ctx.halt.is_set();
    }
}

const TIMING_RUNS: usize = 20;

pub(super) fn time_clipboard<T>(
    ctx: &Ctx,
    pid: u32,
    prepare: impl Fn() -> Result<T, String>,
    press: impl Fn() -> Option<i64>,
    ready: impl Fn() -> bool,
    timeout: &str,
    after: impl Fn() -> Result<(), String>,
) -> Result<Vec<f64>, String> {
    let mut times = Vec::with_capacity(TIMING_RUNS);
    for i in 1..=TIMING_RUNS {
        wait_idle(pid);
        prepare()?;
        sys::empty_clipboard();
        let seq0 = sys::clipboard_sequence();
        let before = ctx.log.mark();
        let t0 = press().ok_or_else(|| format!("timing press {i} was refused"))?;
        let end = Instant::now() + CLIPBOARD_LIMIT;
        // The ordinary polling delay can exceed the whole latency being measured.
        let t1 = loop {
            if Instant::now() >= end {
                return Err(format!("timing press {i}: {timeout}"));
            }
            if sys::clipboard_sequence() != seq0 && ready() {
                break ctx.clock.now();
            }
            std::thread::yield_now();
        };
        after()?;
        ctx.log
            .wait_for_more(file::ON_CLIPBOARD, &before, wait::LIMIT)?;
        times.push(ctx.clock.ms(t0, t1));
    }
    Ok(times)
}

pub(super) fn print_times(label: &str, times: &[f64]) -> Result<(), String> {
    let (med, p95) = median_p95(times).ok_or("no timing samples")?;
    let note = sys::provisional_note();
    println!(
        "     {label} key_to_clipboard_ms median={med:.2} p95={p95:.2} n={}{note}",
        times.len()
    );
    Ok(())
}

pub(super) enum Tools {
    Editor,
    Pin,
    File { record: bool },
    Reading { full: bool, copy: bool },
}

impl Tools {
    pub fn apply(
        self,
        ctx: &Ctx,
        pid: u32,
        mode: &str,
        quick_markup: bool,
        preview: bool,
        preview_seconds: u32,
    ) -> Result<(), String> {
        let full = matches!(self, Self::Reading { full: true, .. });
        let record = matches!(self, Self::File { record: true });
        let (keys, extractor) = match self {
            Self::Pin => ("", ""),
            _ => (
                "take_text_key = true\ntake_picker_key = true\n",
                "extractor_auto_copy = false\n",
            ),
        };
        let pins = match self {
            Self::Editor => "pins = true\n",
            Self::Pin => "pins = true\npin_hint_shown = 3\n",
            _ => "",
        };
        let picker = match self {
            Self::Editor | Self::Reading { copy: false, .. } => "picker_copy_on_click = false\n",
            Self::Reading { .. } => "picker_copy_on_click = true\n",
            _ => "",
        };
        let mut text = format!(
            "{}\
             [shortcuts]\ntake_print_screen = {full}\nprint_screen_full_screen = {full}\n\
             take_window_key = false\ntake_record_key = {record}\n{keys}\
             [screenshots]\nmode = \"{mode}\"\nquick_markup = {quick_markup}\n\
             pointer = false\nauto_save = false\nauto_copy_edits = false\n{picker}\
             folder = '{}'\npreview = {preview}\npreview_seconds = {preview_seconds}\n\
             copied_toast = false\nsound = false\nstart_tool = \"select\"\n{pins}\
             rectangle_zones = \"off\"\nzones_hint_shown = 3\nmagnifier_hint_shown = 3\n\
             [text]\nenabled = true\n{extractor}",
            snip_e2e::TEST_GENERAL_SETTINGS,
            ctx.shots.display()
        );
        if record {
            // With --unfocused the full-screen pattern counts as a game, and Win+Shift+R would
            // record it at once instead of opening the overlay.
            text.push_str("[recording]\ngame_mode = false\n");
        }
        ctx.apply_settings(text)?;
        wait_idle(pid);
        Ok(())
    }
}
