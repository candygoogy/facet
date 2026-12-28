//! `[screenshots] pointer`: the pointer as it was at the freeze belongs to every
//! screenshot, and to nothing else. The whole screen taken with the pointer at one place
//! is the reference; every other way to take the same place must give the same pixels.

use snip_geometry::{Bitmap, Rect, dip_to_px};
use snip_ipc::{Reply, Request};
use snip_settings::ModeName;

use super::{
    CLIPBOARD_LIMIT, Ctx, OVERLAY, check_rect, click, clipboard_picture, drag, drop_saved_files,
    line, pick_colour, sys, take_saved_file, trigger_at, wait, wait_idle,
};

const PIN: &str = "snip.pin";

/// The delay is 3 s; the picture follows at once.
const DELAYED_LIMIT: std::time::Duration = std::time::Duration::from_secs(6);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Case {
    PrintScreen,
    Rectangle,
    Markup,
    Cut,
    Away,
    Window,
    WindowBehind,
    Pin,
    Delay,
    Picker,
    Off,
    Changing,
}

struct Shot<'a> {
    ctx: &'a Ctx,
    pid: u32,
    /// The front window of `pattern --zones`.
    front: Rect,
    /// The pointer's place at the freeze, over the front window.
    at: (i32, i32),
}

pub(super) fn run(ctx: &Ctx, pid: u32, report: &mut impl FnMut(String, Result<(), String>)) {
    let setup = (|| {
        let pattern = ctx.start_pattern(&["--zones"])?;
        let [left, top, right, bottom] = sys::windows_of(pattern.pid(), "snip-e2e-pattern-part")
            .into_iter()
            .find(|&h| sys::is_visible(h))
            .and_then(sys::window_rect)
            .ok_or("no front window")?;
        let front = Rect {
            left,
            top,
            right,
            bottom,
        };
        let shot = Shot {
            ctx,
            pid,
            front,
            at: (left + 200, top + 150),
        };
        let reference = shot.full_screen()?;
        shot.check_reference(&reference)?;
        Ok::<_, String>((pattern, shot, reference))
    })();
    let (_pattern, shot, reference) = match setup {
        Ok(s) => s,
        Err(why) => {
            drop_saved_files(ctx);
            return report("pointer in screenshots, whole screen".to_owned(), Err(why));
        }
    };
    report("pointer in screenshots, whole screen".to_owned(), Ok(()));
    for (case, name) in [
        (Case::PrintScreen, "PrtScn"),
        (Case::Rectangle, "zone, Quick markup off"),
        (Case::Markup, "zone, Quick markup on"),
        (Case::Cut, "zone whose edge cuts the pointer"),
        (Case::Away, "zone away from the pointer has none"),
        (Case::Window, "the window under the pointer"),
        (Case::WindowBehind, "a window behind it has none"),
        (Case::Pin, "pinned zone"),
        (Case::Delay, "delay takes the pointer's last place"),
        (Case::Picker, "the colour picker reads under it"),
        (Case::Off, "switched off"),
        (Case::Changing, "quick captures show what is there now"),
    ] {
        let result = shot.run_case(case, &reference);
        if result.is_err() {
            for class in [OVERLAY, PIN] {
                for h in sys::windows_of(pid, class) {
                    if sys::is_visible(h) {
                        sys::close_window(h);
                    }
                }
            }
            drop_saved_files(ctx);
        }
        report(format!("pointer in screenshots, {name}"), result);
    }
}

fn crop(b: &Bitmap, from: Rect, r: Rect) -> Vec<Option<[u8; 4]>> {
    (r.top..r.bottom)
        .flat_map(|y| (r.left..r.right).map(move |x| (x, y)))
        .map(|(x, y)| b.pixel((x - from.left) as u32, (y - from.top) as u32))
        .collect()
}

impl Shot<'_> {
    fn settings(&self, mode: &str, quick: bool, pointer: bool, keys: bool) -> Result<(), String> {
        self.ctx.apply_settings(format!(
            "{}\
             [shortcuts]\ntake_print_screen = {keys}\nprint_screen_full_screen = {keys}\n\
             take_record_key = false\n\
             [screenshots]\nmode = \"{mode}\"\nquick_markup = {quick}\npointer = {pointer}\n\
             auto_save = true\nfolder = '{}'\npreview = false\ncopied_toast = false\n\
             sound = false\nstart_tool = \"select\"\npins = true\npin_hint_shown = 3\n\
             rectangle_zones = \"off\"\nzones_hint_shown = 3\nmagnifier_slow_pointer = false\n\
             magnifier_hint_shown = 3\n",
            snip_e2e::TEST_GENERAL_SETTINGS,
            self.ctx.shots.display()
        ))?;
        wait_idle(self.pid);
        Ok(())
    }

    /// The clipboard's picture, once the overlay is gone and the file holds the same.
    fn delivered(&self) -> Result<Bitmap, String> {
        wait::window(self.pid, OVERLAY, false, wait::LIMIT)?;
        let clip = clipboard_picture(CLIPBOARD_LIMIT)?;
        if take_saved_file(self.ctx)? != clip {
            return Err("the saved file and the clipboard differ".to_owned());
        }
        Ok(clip)
    }

    fn full_screen(&self) -> Result<Bitmap, String> {
        self.settings("full-screen", false, true, false)?;
        self.whole_at(self.at)
    }

    fn whole_at(&self, at: (i32, i32)) -> Result<Bitmap, String> {
        trigger_at(self.ctx, self.pid, false, at)?;
        self.delivered()
    }

    /// Captures close together may share a texture. None may hold the pointer or the
    /// screen of the one before.
    fn check_changing(&self) -> Result<(), String> {
        let ctx = self.ctx;
        let (x, y) = self.at;
        let places = [(x, y), (x + 9, y + 5), (x + 300, y - 20), (x - 150, y + 90)];
        self.settings("full-screen", false, true, false)?;
        for at in places {
            self.check_pointer_at(&self.whole_at(at)?, at)?;
        }
        self.settings("full-screen", false, false, false)?;
        let all = ctx.primary().bounds;
        check_rect(ctx, &self.whole_at(self.at)?, all)?;
        // Another pattern in front, with a patch of text; then gone again.
        let patch = super::text::patch(ctx)?.patch;
        let old = ctx.pattern_pid.get();
        let shown = ctx.start_pattern(&["--text"]).and_then(|text| {
            let whole = self.whole_at((all.left + 100, all.top + 100));
            drop(text);
            whole
        });
        ctx.pattern_pid.set(old);
        let shown = shown?;
        let (mut changed, mut outside) = (0u32, 0u32);
        for py in all.top..all.bottom {
            for px in all.left..all.right {
                if self.drawn(&shown, px, py) {
                    changed += 1;
                    if !patch.contains(snip_geometry::Point { x: px, y: py }) {
                        outside += 1;
                    }
                }
            }
        }
        if changed < 1000 || outside > 0 {
            return Err(format!(
                "the new window: {changed} pixels of its text, {outside} outside it"
            ));
        }
        wait::until(wait::LIMIT, "the first pattern in front again", || {
            ctx.pattern_covers()
        })?;
        check_rect(ctx, &self.whole_at(self.at)?, all)
    }

    /// Whether a pixel of the primary monitor's picture differs from the pattern.
    fn drawn(&self, whole: &Bitmap, x: i32, y: i32) -> bool {
        let p = self.ctx.primary().bounds;
        whole.pixel((x - p.left) as u32, (y - p.top) as u32) != Some(self.ctx.expected(x, y))
    }

    /// The pointer starts at its hotspot, reaches no further than an arrow does, and the
    /// rest of the screen is the pattern.
    fn check_reference(&self, whole: &Bitmap) -> Result<(), String> {
        self.check_pointer_at(whole, self.at)
    }

    fn check_pointer_at(&self, whole: &Bitmap, at: (i32, i32)) -> Result<(), String> {
        let p = self.ctx.primary().bounds;
        if whole.size != p.size() {
            return Err(format!("size {:?}, not the monitor's", whole.size));
        }
        let reach = dip_to_px(40.0, self.ctx.primary().scale_percent) as u32;
        let (mut drawn, mut tip) = (0u32, false);
        for y in p.top..p.bottom {
            for x in p.left..p.right {
                if !self.drawn(whole, x, y) {
                    continue;
                }
                let distance = x.abs_diff(at.0).max(y.abs_diff(at.1));
                if distance > reach {
                    return Err(format!("({x}, {y}) differs away from the pointer"));
                }
                drawn += 1;
                tip |= distance <= 3;
            }
        }
        if drawn < 50 || !tip {
            return Err(format!("no pointer in the picture ({drawn} pixels drawn)"));
        }
        Ok(())
    }

    /// `actual` is the reference over `r`.
    fn same(&self, reference: &Bitmap, actual: &Bitmap, r: Rect) -> Result<(), String> {
        if actual.size != r.size() {
            return Err(format!("size {:?}, expected {:?}", actual.size, r.size()));
        }
        let want = crop(reference, self.ctx.primary().bounds, r);
        let got = crop(actual, r, r);
        match want.iter().zip(&got).filter(|(a, b)| a != b).count() {
            0 => Ok(()),
            n => Err(format!("{n} pixels differ from the whole screen's picture")),
        }
    }

    fn zone(&self) -> Rect {
        let (x, y) = self.at;
        Rect {
            left: x - 120,
            top: y - 100,
            right: x + 280,
            bottom: y + 200,
        }
    }

    fn select(&self, r: Rect) -> Result<(), String> {
        drag(&line((r.left, r.top), (r.right - 1, r.bottom - 1)))
    }

    fn run_case(&self, case: Case, reference: &Bitmap) -> Result<(), String> {
        let ctx = self.ctx;
        let (x, y) = self.at;
        let zone = self.zone();
        match case {
            Case::PrintScreen => {
                self.settings("rectangle", false, true, true)?;
                sys::empty_clipboard();
                if !sys::move_to(x, y) {
                    return Err("could not position the pointer".to_owned());
                }
                ctx.ready_to_trigger()?;
                if !sys::press_print_screen() {
                    return Err("the key press was refused".to_owned());
                }
                // PrtScn takes every monitor; the primary's part is the reference.
                let whole = self.delivered()?;
                let all = ctx.virtual_bounds();
                let p = ctx.primary().bounds;
                if whole.size != all.size() || crop(&whole, all, p) != crop(reference, p, p) {
                    return Err("differs from the whole screen's picture".to_owned());
                }
                Ok(())
            }
            Case::Rectangle | Case::Markup | Case::Cut => {
                let quick = case == Case::Markup;
                self.settings("rectangle", quick, true, false)?;
                trigger_at(ctx, self.pid, true, self.at)?;
                let r = if case == Case::Cut {
                    Rect {
                        left: x + 5,
                        top: y + 7,
                        ..zone
                    }
                } else {
                    zone
                };
                if case == Case::Cut && !(r.top..r.bottom).any(|y| self.drawn(reference, r.left, y))
                {
                    return Err("the zone's edge does not cut the pointer".to_owned());
                }
                self.select(r)?;
                if quick {
                    sys::press_enter();
                }
                self.same(reference, &self.delivered()?, r)
            }
            Case::Away => {
                self.settings("rectangle", false, true, false)?;
                trigger_at(ctx, self.pid, true, self.at)?;
                let away = zone.translate(500, 0);
                self.select(away)?;
                check_rect(ctx, &self.delivered()?, away)
            }
            Case::Window => {
                self.settings("window", false, true, false)?;
                trigger_at(ctx, self.pid, true, self.at)?;
                click(x + 60, y + 60)?;
                self.same(reference, &self.delivered()?, self.front)
            }
            Case::WindowBehind => {
                self.settings("window", false, true, false)?;
                trigger_at(ctx, self.pid, true, self.at)?;
                click(self.front.left + 40, self.front.bottom + 80)?;
                check_rect(ctx, &self.delivered()?, ctx.virtual_bounds())
            }
            Case::Pin => {
                self.settings("rectangle", true, true, false)?;
                trigger_at(ctx, self.pid, true, self.at)?;
                self.select(zone)?;
                if !sys::press_ctrl(u16::from(b'T')) {
                    return Err("the key press was refused".to_owned());
                }
                wait::window(self.pid, PIN, true, wait::LIMIT)?;
                let saved = take_saved_file(ctx)?;
                for h in sys::windows_of(self.pid, PIN) {
                    if sys::is_visible(h) {
                        sys::close_window(h);
                    }
                }
                wait::window(self.pid, PIN, false, wait::LIMIT)?;
                self.same(reference, &saved, zone)
            }
            Case::Delay => {
                self.settings("full-screen", false, true, false)?;
                sys::empty_clipboard();
                if !sys::move_to(x, y) {
                    return Err("could not position the pointer".to_owned());
                }
                ctx.ready_to_trigger()?;
                let before = sys::clipboard_sequence();
                let pipe =
                    snip_ipc::session_pipe_name(Some(&ctx.data)).map_err(|e| format!("{e:?}"))?;
                let ask = Request::Capture {
                    mode: Some(ModeName::FullScreen),
                    delay_seconds: 3,
                };
                match snip_ipc::send(&pipe, &ask, 5000) {
                    Ok(Reply::Ok) => {}
                    other => return Err(format!("the delayed capture: {other:?}")),
                }
                let last = (x + 300, y + 60);
                if !sys::move_to(last.0, last.1) {
                    return Err("could not move the pointer during the delay".to_owned());
                }
                wait::clipboard_change(before, DELAYED_LIMIT)?;
                self.check_pointer_at(&self.delivered()?, last)
            }
            Case::Picker => {
                // The arrow's body, where its colour is furthest from the pattern's.
                let far = |(px, py): (i32, i32)| {
                    let p = ctx.primary().bounds;
                    let got = reference.pixel((px - p.left) as u32, (py - p.top) as u32)?;
                    let want = ctx.expected(px, py);
                    (0..3).map(|c| got[c].abs_diff(want[c])).max()
                };
                let at = (y..y + 24)
                    .flat_map(|py| (x..x + 16).map(move |px| (px, py)))
                    .max_by_key(|&p| far(p))
                    .filter(|&p| far(p) >= Some(60))
                    .ok_or("no pointer pixel to pick")?;
                self.settings("rectangle", true, true, false)?;
                pick_colour(ctx, self.pid, self.at, at)
            }
            Case::Changing => self.check_changing(),
            Case::Off => {
                self.settings("rectangle", false, false, false)?;
                trigger_at(ctx, self.pid, true, self.at)?;
                self.select(zone)?;
                check_rect(ctx, &self.delivered()?, zone)
            }
        }
    }
}
