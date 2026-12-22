//! Focused Facet benchmarks that never request a copy or save.
use super::{
    Args, Ctx, Duplication, OVERLAY, differs, drag, grant_foreground, idle, line, median_p95, sys,
    wait,
};
use std::time::{Duration, Instant};

const PIN: &str = "snip.pin";

/// Channel-delta tolerance for the fading picker bar probe: at 240 Hz (4.17 ms), 1 refresh
/// into the 83 ms linear fade (`opacity = 5%`) changes the bar centre pixel by 8 levels in
/// Light+Transparency and 3 levels in Dark+Transparency, both missed by `PROBE_TOLERANCE = 8`.
/// Comparing against the live pre-key settled baseline pixel with tolerance 1 (`>= 2`)
/// rejects unchanged frames and 1-LSB rounding noise while catching the first bar frame.
const PICKER_PROBE_TOLERANCE: i16 = 1;

fn picker_differs(a: [u8; 4], b: [u8; 4]) -> bool {
    (0..3).any(|i| (i16::from(a[i]) - i16::from(b[i])).abs() > PICKER_PROBE_TOLERANCE)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Action {
    Picker,
    Pin,
}

impl Action {
    fn matches_open(self, line: &str) -> bool {
        snip_e2e::smooth::activation(line) == Some("Focused")
            && super::log_word(line, "text_extractor") == Some("false")
            && super::log_word(line, "color_picker")
                == Some(if self == Self::Picker {
                    "true"
                } else {
                    "false"
                })
    }

    fn names(self) -> (&'static str, &'static str) {
        match self {
            Self::Picker => ("picker", "key_to_picker_ms"),
            Self::Pin => ("pin", "confirm_to_pin_ms"),
        }
    }
}

// On errors (including unwinding), drop Core first so even an already
// queued capture cannot outlive the pattern. Rust drops fields in declaration order.
struct Covered<T> {
    core: T,
    pattern: T,
}

pub(super) fn run(
    action: Action,
    args: &Args,
    ctx: &Ctx,
    core: super::Proc,
    header: String,
) -> Result<(String, bool), String> {
    let m = ctx.primary();
    let p = m.bounds;
    // Leave room for the capture bar, the 400 x 300 selection and its tools.
    let top = snip_geometry::dip_to_px(100.0, m.scale_percent);
    if p.width() < 600 || p.height() < (top * 2 + 300) as u32 {
        return Err("primary monitor too small for the benchmark".to_owned());
    }
    let a = (p.left + 100, p.top + top);
    let b = (a.0 + 399, a.1 + 299);
    ctx.write_settings_with("rectangle", action == Action::Pin, false, false)?;
    let pid = core.pid();
    let covered = Covered {
        core,
        pattern: ctx.start_pattern(&[])?,
    };
    let mut probe = match action {
        Action::Picker => {
            // The picker does not dim the desktop. Probe the centre of its bar.
            let bar = snip_render::color_picker_bar_for(
                m,
                [0; 4],
                snip_render::ColorFormat::Hex,
                false,
                false,
            )
            .rect;
            let x = bar.left + (bar.right - bar.left) / 2;
            let y = bar.top + (bar.bottom - bar.top) / 2;
            let expected = ctx.expected(x, y);
            Some((
                Duplication::fixed_primary_probe()?,
                (x - p.left) as u32,
                (y - p.top) as u32,
                expected,
            ))
        }
        Action::Pin => None,
    };
    let (name, metric) = action.names();
    let lead = Duration::from_millis(args.prefix_lead_ms.into());
    let mut times = Vec::new();
    for run in 1..=args.runs {
        wait::window(pid, OVERLAY, false, wait::LIMIT)?;
        wait::window(pid, PIN, false, wait::LIMIT)?;
        std::thread::sleep(
            Duration::from_millis(300) + Duration::from_secs(args.gap_seconds.into()),
        );
        if !sys::move_to(a.0, a.1) {
            return Err("could not position the pointer".to_owned());
        }
        let before = ctx.log.mark();
        let focus = ctx.ready_to_trigger()?;
        let baseline = if let Some((dup, x, y, expected)) = &mut probe {
            // Validate the actual sample location before each key, including after
            // closing the previous overlay. Propagate access loss, even while draining.
            let deadline = Instant::now() + wait::LIMIT;
            let mut clean = None;
            loop {
                if Instant::now() >= deadline {
                    return Err("picker probe did not settle on the test pattern".to_owned());
                }
                ctx.pattern_shown()?;
                match dup.next(if clean.is_some() { 0 } else { 50 }, *x, *y)? {
                    Some((_, pixel)) => {
                        clean = (!differs(pixel, *expected)).then_some(pixel);
                    }
                    None if clean.is_some() => break clean,
                    None => {}
                }
            }
        } else {
            None
        };
        let letter = if action == Action::Picker { b'C' } else { b'S' };
        let start = sys::press_win_shift_with(&ctx.clock, letter, lead, || {
            (!args.grant_foreground || grant_foreground(ctx, pid))
                && !ctx.halt.is_set()
                && ctx.pattern_covers()
                && sys::foreground_window() == focus
        })
        .ok_or("shortcut refused or the test pattern lost coverage or focus")?;
        // Observe the picker before reading logs, which can take more than one frame.
        let picker_ms = if let Some((dup, x, y, expected)) = &mut probe {
            let at = first_change(start, baseline.unwrap_or(*expected), || {
                ctx.pattern_shown()?;
                dup.next(50, *x, *y)
            })?;
            Some(ctx.clock.ms(start, at))
        } else {
            None
        };
        let opened = ctx
            .log
            .wait_for_more(super::CAPTURE_SHOWN, &before, wait::LIMIT)?;
        if !action.matches_open(&opened) {
            return Err(format!(
                "run {run} did not open the focused {name} scenario"
            ));
        }
        wait::overlay(pid, wait::LIMIT)?;
        let ms = if let Some(ms) = picker_ms {
            check_overlay(ctx, pid)?;
            if !sys::press_key(0x1b) {
                return Err("Esc was refused".to_owned());
            }
            wait::window(pid, OVERLAY, false, wait::LIMIT)?;
            ms
        } else {
            pin(ctx, pid, a, b)?
        };
        println!("run={run} {metric}={ms:.2}");
        times.push(ms);
    }
    drop(probe);
    drop(covered.pattern);
    let (median, p95) = median_p95(&times).ok_or("no timings")?;
    let mut lines = vec![
        header,
        format!(
            "tool=snip scenario={name} runs={} monitors={} gap_s={} prefix_lead_ms={} grant_foreground={}",
            args.runs,
            ctx.layout.monitors().len(),
            args.gap_seconds,
            args.prefix_lead_ms,
            args.grant_foreground
        ),
        format!(
            "{metric} median={median:.2} p95={p95:.2} n={} missed=0",
            times.len()
        ),
    ];
    if args.idle_minutes > 0 {
        lines.extend(idle(pid, args.idle_minutes));
    }
    ctx.stop_snip(covered.core);
    Ok((lines.join("\n") + "\n", true))
}

// Do not send a follow-up key into another app if the overlay lost focus.
fn check_overlay(ctx: &Ctx, pid: u32) -> Result<isize, String> {
    ctx.pattern_shown()?;
    ctx.stop_on_foreign_core()?;
    wait::until(wait::LIMIT, "the test overlay in front", || {
        sys::windows_of(pid, OVERLAY).contains(&sys::foreground_window())
    })?;
    let h = sys::foreground_window();
    if !sys::windows_of(pid, OVERLAY).contains(&h) || !sys::is_visible(h) {
        return Err("the test overlay does not have focus".to_owned());
    }
    Ok(h)
}

// A pointer-only update has no presentation time. A queued picture may also
// predate the final key press, even after draining the duplication session.
fn first_change(
    start: i64,
    baseline: [u8; 4],
    mut next: impl FnMut() -> Result<Option<(i64, [u8; 4])>, String>,
) -> Result<i64, String> {
    let deadline = Instant::now() + wait::LIMIT;
    while Instant::now() < deadline {
        if let Some((at, pixel)) = next()?
            && at >= start
            && picker_differs(pixel, baseline)
        {
            return Ok(at);
        }
    }
    Err("no changed frame at the picker bar".to_owned())
}

fn pin(ctx: &Ctx, pid: u32, a: (i32, i32), b: (i32, i32)) -> Result<f64, String> {
    let overlay = check_overlay(ctx, pid)?;
    if sys::window_at(a.0, a.1) != overlay || sys::window_at(b.0, b.1) != overlay {
        return Err("selection is outside the test overlay".to_owned());
    }
    drag(&line(a, b))?;
    check_overlay(ctx, pid)?;
    let start = ctx.clock.now();
    if !sys::press_ctrl(u16::from(b'T')) {
        return Err("Ctrl+T was refused".to_owned());
    }
    // The picture can be identical to the pattern underneath. Verify the owner,
    // bounds and hit target across two compositor passes instead of comparing colours.
    let centre = (a.0 + (b.0 - a.0) / 2, a.1 + (b.1 - a.1) / 2);
    let bounds = [a.0, a.1, b.0 + 1, b.1 + 1];
    let at_selection = |h| {
        h != overlay
            && h != 0
            && sys::window_rect(h) == Some(bounds)
            && sys::windows_of(pid, PIN).contains(&h)
            && sys::is_visible(h)
    };
    let deadline = Instant::now() + wait::LIMIT;
    let pin = loop {
        if Instant::now() >= deadline {
            return Err("no pin at the selected rectangle".to_owned());
        }
        let h = sys::window_at(centre.0, centre.1);
        if at_selection(h) {
            break h;
        }
        std::thread::yield_now();
    };
    // A pass already in flight can predate the show, as for the pattern window.
    if !snip_win::wait_for_composition() || !snip_win::wait_for_composition() {
        return Err("could not wait for pin composition".to_owned());
    }
    let end = ctx.clock.now();
    if sys::window_at(centre.0, centre.1) != pin || !at_selection(pin) {
        return Err("pin lost its position during composition".to_owned());
    }
    if !sys::close_window(pin) {
        return Err("could not close the test pin".to_owned());
    }
    wait::window(pid, PIN, false, wait::LIMIT)?;
    Ok(ctx.clock.ms(start, end))
}

#[cfg(test)]
mod tests {
    use super::Action;

    #[test]
    fn failed_run_ends_core_before_removing_the_pattern() {
        use std::cell::RefCell;
        struct Child<'a>(&'a RefCell<Vec<&'static str>>, &'static str);
        impl Drop for Child<'_> {
            fn drop(&mut self) {
                self.0.borrow_mut().push(self.1);
            }
        }
        let order = RefCell::new(Vec::new());
        let fail = || {
            let _covered = super::Covered {
                core: Child(&order, "core"),
                pattern: Child(&order, "pattern"),
            };
            Err::<(), _>("lost focus")
        };
        assert!(fail().is_err());
        assert_eq!(*order.borrow(), ["core", "pattern"]);
    }

    #[test]
    fn picker_times_the_first_changed_picture_after_the_key() {
        let mut frames = [
            None,
            Some((9, [255; 4])),
            Some((10, [0; 4])),
            Some((11, [1, 0, 0, 255])),
            Some((12, [3, 1, 3, 255])),
            Some((14, [255; 4])),
        ]
        .into_iter();
        assert_eq!(
            super::first_change(10, [0; 4], || Ok(frames.next().unwrap())),
            Ok(12)
        );
        // Light+transparency Frame 1 at 240 Hz (t = 4.17 ms, opacity = 5%) changes the bar
        // centre pixel by [5, 8, 6] (max_d = 8), which PROBE_TOLERANCE = 8 previously missed.
        let mut light_frame1 = [
            Some((10, [128, 60, 112, 255])),
            Some((11, [133, 68, 118, 255])),
        ]
        .into_iter();
        assert_eq!(
            super::first_change(10, [128, 60, 112, 255], || Ok(light_frame1.next().unwrap())),
            Ok(11)
        );
        assert_eq!(
            super::first_change(10, [0; 4], || Err("lost".into())),
            Err("lost".into())
        );
    }

    #[test]
    fn only_a_focused_open_of_the_requested_tool_counts() {
        let line =
            "capture: overlay shown activation=Focused text_extractor=false color_picker=true";
        let shot = line.replace("color_picker=true", "color_picker=false");
        assert!(Action::Picker.matches_open(line));
        assert!(Action::Pin.matches_open(&shot));
        assert!(!Action::Pin.matches_open(line));
        assert!(!Action::Picker.matches_open(&shot));
        assert!(!Action::Picker.matches_open(&line.replace("Focused", "Unfocused")));
        assert!(
            !Action::Pin.matches_open(&shot.replace("text_extractor=false", "text_extractor=true"))
        );
        assert!(!Action::Pin.matches_open("activation=Focused"));
    }
}
