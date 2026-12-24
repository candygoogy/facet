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
/// A candidate must leave the settled pre-key noise range by at least `>= 2` levels in the
/// bar's direction and be confirmed by a later frame while keeping the first timestamp.
const PICKER_PROBE_TOLERANCE: i16 = 1;

/// How long the probe's pixel must stay clean while other pictures keep coming.
const STEADY: Duration = Duration::from_millis(100);

/// The next picture within `timeout_ms`; `None` only when none came in all that time. A
/// pointer-only update ([`Duplication::next`]'s other `None`) is not a quiet window.
fn next_picture(
    timeout_ms: u32,
    mut next: impl FnMut(u32) -> Result<Option<(i64, [u8; 4])>, String>,
) -> Result<Option<(i64, [u8; 4])>, String> {
    let until = Instant::now() + Duration::from_millis(timeout_ms.into());
    loop {
        let left = until.saturating_duration_since(Instant::now());
        let picture = next(left.as_millis() as u32)?;
        if picture.is_some() || Instant::now() >= until {
            return Ok(picture);
        }
    }
}

/// Picker bar surface colour (BGR) in Light (`#FCFCFC`) and Dark (`#2C2C2C`) themes,
/// matching `snip-render`'s bar surface.
const PICKER_BAR_LIGHT: [u8; 3] = [0xfc, 0xfc, 0xfc];
const PICKER_BAR_DARK: [u8; 3] = [0x2c, 0x2c, 0x2c];

fn picker_bar_target() -> [u8; 3] {
    if snip_win::is_dark_mode() {
        PICKER_BAR_DARK
    } else {
        PICKER_BAR_LIGHT
    }
}

/// Settled pre-key BGR noise envelope at the picker bar's probe pixel, plus the expected bar
/// surface colour direction. Includes both the observed settled pre-key samples and the
/// nominal pattern pixel so a return to the pattern colour never leaves `[lo, hi]`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PickerBaseline {
    lo: [u8; 3],
    hi: [u8; 3],
    target: [u8; 3],
}

impl PickerBaseline {
    fn from_settled(expected: [u8; 4], lo: [u8; 3], hi: [u8; 3], target: [u8; 3]) -> Self {
        let mut out_lo = lo;
        let mut out_hi = hi;
        for i in 0..3 {
            out_lo[i] = out_lo[i].min(expected[i]);
            out_hi[i] = out_hi[i].max(expected[i]);
        }
        Self {
            lo: out_lo,
            hi: out_hi,
            target,
        }
    }

    /// Distance `pixel` has moved out of `[lo, hi]` toward `target`, or `None` if it is
    /// still within the noise band or moved away from the bar's colour direction.
    fn bar_progress(&self, pixel: [u8; 4]) -> Option<i16> {
        let mut forward = 0i16;
        let mut backward = 0i16;
        for i in 0..3 {
            let p = i16::from(pixel[i]);
            let lo = i16::from(self.lo[i]);
            let hi = i16::from(self.hi[i]);
            let target = i16::from(self.target[i]);
            if target > hi {
                forward = forward.max((p - hi).max(0));
                backward = backward.max((lo - p).max(0));
            } else if target < lo {
                forward = forward.max((lo - p).max(0));
                backward = backward.max((p - hi).max(0));
            }
        }
        (forward > PICKER_PROBE_TOLERANCE && backward <= PICKER_PROBE_TOLERANCE).then_some(forward)
    }
}

/// Captures a stable pre-key baseline at the picker bar's centre pixel before pressing the
/// shortcut. Refuses unstable baselines whose clean samples drift by more than
/// [`PICKER_PROBE_TOLERANCE`]. Settled after a quiet window, or [`STEADY`] of clean samples
/// where pictures keep coming.
fn settle_picker_baseline(
    expected: [u8; 4],
    target: [u8; 3],
    mut next: impl FnMut(u32) -> Result<Option<(i64, [u8; 4])>, String>,
) -> Result<PickerBaseline, String> {
    let deadline = Instant::now() + wait::LIMIT;
    let mut clean: Option<([u8; 3], [u8; 3])> = None;
    let mut since = Instant::now();
    loop {
        if Instant::now() >= deadline {
            return Err("picker probe did not settle on the test pattern".to_owned());
        }
        // Once a clean pattern frame arrives, poll a short quiet window (20 ms) to catch
        // any active instability or unfinished fade tail before accepting the baseline.
        match next(if clean.is_some() { 20 } else { 50 })? {
            Some((_, pixel)) => {
                if differs(pixel, expected) {
                    clean = None;
                } else {
                    let bgr = [pixel[0], pixel[1], pixel[2]];
                    match clean {
                        None => {
                            clean = Some((bgr, bgr));
                            since = Instant::now();
                        }
                        Some((lo, hi)) => {
                            let new_lo = [lo[0].min(bgr[0]), lo[1].min(bgr[1]), lo[2].min(bgr[2])];
                            let new_hi = [hi[0].max(bgr[0]), hi[1].max(bgr[1]), hi[2].max(bgr[2])];
                            if (0..3).any(|i| {
                                i16::from(new_hi[i]) - i16::from(new_lo[i]) > PICKER_PROBE_TOLERANCE
                            }) {
                                return Err("picker probe baseline is unstable".to_owned());
                            }
                            clean = Some((new_lo, new_hi));
                            if since.elapsed() >= STEADY {
                                return Ok(PickerBaseline::from_settled(
                                    expected, new_lo, new_hi, target,
                                ));
                            }
                        }
                    }
                }
            }
            None => {
                if let Some((lo, hi)) = clean {
                    return Ok(PickerBaseline::from_settled(expected, lo, hi, target));
                }
            }
        }
    }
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
            Some(settle_picker_baseline(
                *expected,
                picker_bar_target(),
                |timeout_ms| {
                    ctx.pattern_shown()?;
                    next_picture(timeout_ms, |ms| dup.next(ms, *x, *y))
                },
            )?)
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
        let picker_ms = if let Some((dup, x, y, _)) = &mut probe {
            let base = baseline.ok_or("missing settled picker baseline")?;
            let at = first_change(start, base, || {
                ctx.pattern_shown()?;
                next_picture(50, |ms| dup.next(ms, *x, *y))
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
// Returns the timestamp of the first detectable centre-pixel change out of `baseline` in
// the bar's colour direction, confirmed by a later non-retreating frame (or after a quiet
// poll when a single full-strength frame exceeds `PROBE_TOLERANCE`, e.g. animations off).
fn first_change(
    start: i64,
    baseline: PickerBaseline,
    mut next: impl FnMut() -> Result<Option<(i64, [u8; 4])>, String>,
) -> Result<i64, String> {
    let deadline = Instant::now() + wait::LIMIT;
    let mut candidate: Option<(i64, i16)> = None;
    while Instant::now() < deadline {
        match next()? {
            Some((at, pixel)) if at >= start => match baseline.bar_progress(pixel) {
                Some(progress) => match candidate {
                    Some((first_at, first_progress))
                        if at > first_at && progress >= first_progress =>
                    {
                        return Ok(first_at);
                    }
                    Some((first_at, _)) if at == first_at => {}
                    _ => candidate = Some((at, progress)),
                },
                None => candidate = None,
            },
            Some(_) => {}
            None => {
                if let Some((first_at, progress)) = candidate
                    && progress > super::PROBE_TOLERANCE
                {
                    return Ok(first_at);
                }
            }
        }
    }
    Err("no changed frame at the picker bar".to_owned())
}

pub(super) fn pin(ctx: &Ctx, pid: u32, a: (i32, i32), b: (i32, i32)) -> Result<f64, String> {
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
        let light_zero = super::PickerBaseline::from_settled(
            [0, 0, 0, 255],
            [0, 0, 0],
            [0, 0, 0],
            super::PICKER_BAR_LIGHT,
        );
        let mut frames = [
            None,
            Some((9, [255; 4])),
            Some((10, [0; 4])),
            Some((11, [1, 0, 0, 255])),
            Some((12, [3, 1, 3, 255])),
            Some((13, [6, 4, 6, 255])),
            Some((14, [255; 4])),
        ]
        .into_iter();
        assert_eq!(
            super::first_change(10, light_zero, || Ok(frames.next().flatten())),
            Ok(12)
        );
        // Light+transparency Frame 1 at 240 Hz (t = 4.17 ms, opacity = 5%) changes the bar
        // centre pixel by [5, 8, 6] (max_d = 8), confirmed by Frame 2 [11, 17, 13]: returns
        // Frame 1's timestamp.
        let pattern = [128, 60, 112, 255];
        let light_base = super::PickerBaseline::from_settled(
            pattern,
            [128, 60, 112],
            [128, 60, 112],
            super::PICKER_BAR_LIGHT,
        );
        let mut light_frames = [
            Some((10, pattern)),
            Some((11, [133, 68, 118, 255])),
            Some((12, [139, 77, 125, 255])),
        ]
        .into_iter();
        assert_eq!(
            super::first_change(10, light_base, || Ok(light_frames.next().flatten())),
            Ok(11)
        );
        // Dark+transparency Frame 1 at 240 Hz changes the bar centre pixel by [-3, -1, -3],
        // confirmed by Frame 2 [-5, -3, -4]: returns Frame 1's timestamp.
        let dark_base = super::PickerBaseline::from_settled(
            pattern,
            [128, 60, 112],
            [128, 60, 112],
            super::PICKER_BAR_DARK,
        );
        let mut dark_frames = [
            Some((10, pattern)),
            Some((11, [125, 59, 109, 255])),
            Some((12, [123, 57, 108, 255])),
        ]
        .into_iter();
        assert_eq!(
            super::first_change(10, dark_base, || Ok(dark_frames.next().flatten())),
            Ok(11)
        );
        // Single full-strength frame (e.g. animations off) confirms after a quiet poll.
        let mut instant_frames = [Some((11, [235, 221, 232, 255])), None].into_iter();
        assert_eq!(
            super::first_change(10, light_base, || Ok(instant_frames.next().flatten())),
            Ok(11)
        );
        assert_eq!(
            super::first_change(10, light_zero, || Err("lost".into())),
            Err("lost".into())
        );
    }

    #[test]
    fn picker_rejects_return_to_pattern_colour_after_drifted_baseline() {
        let expected = [128, 60, 112, 255];

        // 1. Unstable pre-key baseline (drifting by >= 2 levels) is refused.
        let mut unstable = [
            Some((1, [128, 61, 112, 255])),
            Some((2, [128, 59, 112, 255])),
        ]
        .into_iter();
        assert!(
            super::settle_picker_baseline(expected, super::PICKER_BAR_LIGHT, |_| {
                Ok(unstable.next().flatten())
            })
            .is_err()
        );

        // 2. Stable drifted pre-key sample (128, 62, 112): post-key return to the pattern
        // (128, 60, 112) must NOT win in Light OR Dark theme, nor may an unconfirmed
        // single-frame glitch or wrong-direction shift.
        for (target, glitch, wrong_dir, frame1, frame2) in [
            (
                super::PICKER_BAR_LIGHT,
                [133, 68, 118, 255],
                [122, 55, 106, 255],
                [133, 68, 118, 255],
                [139, 77, 125, 255],
            ),
            (
                super::PICKER_BAR_DARK,
                [125, 59, 109, 255],
                [135, 68, 118, 255],
                [125, 59, 109, 255],
                [123, 57, 108, 255],
            ),
        ] {
            let mut pre = [Some((1, [128, 62, 112, 255])), None].into_iter();
            let base =
                super::settle_picker_baseline(expected, target, |_| Ok(pre.next().flatten()))
                    .expect("single clean sample followed by quiet poll settles");
            let mut frames = [
                Some((11, expected)),  // return to pattern colour: rejected
                Some((12, wrong_dir)), // opposite direction: rejected
                Some((13, glitch)),    // single-frame bump...
                Some((14, expected)),  // ...followed by return to pattern: rejected
                Some((15, frame1)),    // real bar frame 1 (candidate)
                Some((16, frame2)),    // real bar frame 2 (confirms ts=15)
            ]
            .into_iter();
            assert_eq!(
                super::first_change(10, base, || Ok(frames.next().flatten())),
                Ok(15)
            );
        }
    }

    #[test]
    fn a_pointer_update_is_no_quiet_window_and_steady_pictures_settle() {
        // A pointer-only update (`None` at once), then a picture, inside the same window.
        let mut updates = [None, None, Some((7, [1, 2, 3, 255]))].into_iter();
        assert_eq!(
            super::next_picture(5_000, |_| Ok(updates.next().flatten())),
            Ok(Some((7, [1, 2, 3, 255])))
        );
        assert_eq!(super::next_picture(0, |_| Ok(None)), Ok(None));
        // Pictures without end, all clean: settled all the same.
        let expected = [128, 60, 112, 255];
        let base = super::settle_picker_baseline(expected, super::PICKER_BAR_LIGHT, |_| {
            Ok(Some((1, expected)))
        });
        assert!(base.is_ok());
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
