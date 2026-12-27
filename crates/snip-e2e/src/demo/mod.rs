//! `cargo xtask demo`: scripted takes of Facet at work for the README, filmed over a demo
//! backdrop of our own (`pattern.exe --demo`, [`backdrop`]) that covers every monitor.
//! The takes in order are hero, record, clip, editor, settings, extractor, picker, pin
//! and zones.
//!
//! What is pure lives here and is tested offline: the takes and their order, the human-like
//! pointer paths, the crop of each take, the GIF's tries ([`gif`]) and the backdrop's
//! picture. The filming itself ([`capture`]) and the harness's driver (`harness demo`) need
//! the screen.

pub mod backdrop;
pub mod capture;
pub mod gif;

use snip_geometry::Rect;

/// One take of the demo run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Take {
    /// Win+Shift+S, a rectangle over the note, an arrow drawn, Enter and the copy toast.
    Hero,
    /// Win+Shift+R, a zone, the Start bar, the microphone switch, a short recording, Stop,
    /// the clip window.
    Record,
    /// The clip window: the trim handles dragged, the Create GIF panel opened.
    Clip,
    /// The editor: an arrow, a highlight and a crop.
    Editor,
    /// Home, into Settings and back.
    Settings,
    /// Win+Shift+T over the paragraph: the glow, then the text-copied toast.
    Extractor,
    /// Win+Shift+C, the magnifier over the lake, a click and the colour's swatch.
    Picker,
    /// Win+Shift+S, a selection pinned with Ctrl+T, dragged, zoomed and faded, then Esc.
    Pin,
    /// Rectangle mode: hover over the notes, scroll between levels, click the chart.
    Zones,
}

impl Take {
    /// Every take, in the order a full run films them (the clip take follows the recording
    /// whose clip window it uses).
    pub const ALL: [Take; 9] = [
        Take::Hero,
        Take::Record,
        Take::Clip,
        Take::Editor,
        Take::Settings,
        Take::Extractor,
        Take::Picker,
        Take::Pin,
        Take::Zones,
    ];

    /// Its name, as `--only` and the file names give it.
    pub fn name(self) -> &'static str {
        match self {
            Take::Hero => "hero",
            Take::Record => "record",
            Take::Clip => "clip",
            Take::Editor => "editor",
            Take::Settings => "settings",
            Take::Extractor => "extractor",
            Take::Picker => "picker",
            Take::Pin => "pin",
            Take::Zones => "zones",
        }
    }

    /// The take named `name`.
    pub fn from_name(name: &str) -> Option<Take> {
        Take::ALL.into_iter().find(|t| t.name() == name)
    }

    /// The length it should have, in seconds (the brief's range): the driver's pauses are
    /// set to land inside it.
    pub fn seconds(self) -> (f64, f64) {
        match self {
            Take::Hero => (5.0, 10.0),
            Take::Record => (8.0, 12.0),
            Take::Clip => (5.0, 8.0),
            Take::Editor | Take::Pin => (6.0, 8.0),
            Take::Settings | Take::Extractor | Take::Picker => (4.0, 6.0),
            Take::Zones => (5.0, 7.0),
        }
    }
}

/// The takes `--only` names (comma-separated), in the run's order whatever order they are
/// given in; every take without it.
pub fn takes_from(only: Option<&str>) -> Result<Vec<Take>, String> {
    let Some(only) = only else {
        return Ok(Take::ALL.to_vec());
    };
    let mut asked = Vec::new();
    for name in only.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let take = Take::from_name(name).ok_or_else(|| {
            let names: Vec<&str> = Take::ALL.iter().map(|t| t.name()).collect();
            format!("no take {name:?}; the takes are {}", names.join(", "))
        })?;
        asked.push(take);
    }
    if asked.is_empty() {
        return Err("--only names no take".to_owned());
    }
    Ok(Take::ALL
        .into_iter()
        .filter(|t| asked.contains(t))
        .collect())
}

// ---------- Pointer paths ----------

/// One pointer position of a path: when, in milliseconds from its start, and where.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PathPoint {
    /// Milliseconds from the start of the move.
    pub ms: f64,
    /// Screen position, physical pixels.
    pub x: i32,
    /// Screen position, physical pixels.
    pub y: i32,
}

/// The interval between two pointer moves: the user's mouse reports 125 times a second.
pub const PATH_STEP_MS: f64 = 8.0;

/// How long a hand takes to move the pointer `distance` pixels: 0.4 s for a short hop,
/// growing with the distance to 0.8 s from 1600 pixels on.
pub fn move_ms(distance: f64) -> f64 {
    400.0 + 400.0 * (distance / 1600.0).clamp(0.0, 1.0)
}

/// Minimum-jerk easing: slow out, fast through the middle, slow in, as a hand moves
/// (0 at 0, 1 at 1, flat at both ends).
pub fn ease(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    t * t * t * (10.0 - 15.0 * t + 6.0 * t * t)
}

/// A human-like pointer path from `from` to `to`, lasting [`move_ms`] (or `ms` if given):
/// eased, slightly curved (a bow of about 6 % of the distance to one side, `bend` 1 or
/// -1), one point every [`PATH_STEP_MS`], ending exactly on `to`.
pub fn human_path(from: (i32, i32), to: (i32, i32), ms: Option<f64>, bend: f64) -> Vec<PathPoint> {
    let (dx, dy) = (f64::from(to.0 - from.0), f64::from(to.1 - from.1));
    let distance = dx.hypot(dy);
    let total = ms.unwrap_or_else(|| move_ms(distance)).max(PATH_STEP_MS);
    // The control point of a quadratic curve: the midpoint, pushed sideways.
    let (nx, ny) = if distance > 0.0 {
        (-dy / distance, dx / distance)
    } else {
        (0.0, 0.0)
    };
    let bow = 0.06 * distance * bend.clamp(-1.0, 1.0);
    let c = (
        f64::from(from.0) + dx / 2.0 + nx * bow,
        f64::from(from.1) + dy / 2.0 + ny * bow,
    );
    let steps = (total / PATH_STEP_MS).ceil().max(1.0) as usize;
    (1..=steps)
        .map(|i| {
            let s = ease(i as f64 / steps as f64);
            let u = 1.0 - s;
            let x = u * u * f64::from(from.0) + 2.0 * u * s * c.0 + s * s * f64::from(to.0);
            let y = u * u * f64::from(from.1) + 2.0 * u * s * c.1 + s * s * f64::from(to.1);
            PathPoint {
                ms: total * i as f64 / steps as f64,
                x: x.round() as i32,
                y: y.round() as i32,
            }
        })
        .collect()
}

/// A pen stroke through `points` (a drawn arrow, a highlight), at a hand's steady pace of
/// about `px_per_s` pixels a second, one point every [`PATH_STEP_MS`]; the first point is
/// `points[0]` at 0 ms.
pub fn stroke_path(points: &[(i32, i32)], px_per_s: f64) -> Vec<PathPoint> {
    let Some(&first) = points.first() else {
        return Vec::new();
    };
    let mut out = vec![PathPoint {
        ms: 0.0,
        x: first.0,
        y: first.1,
    }];
    let mut t = 0.0;
    for pair in points.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        let d = f64::from(b.0 - a.0).hypot(f64::from(b.1 - a.1));
        let ms = (d / px_per_s.max(1.0) * 1000.0).max(PATH_STEP_MS);
        let n = (ms / PATH_STEP_MS).ceil().max(1.0) as usize;
        for i in 1..=n {
            let s = i as f64 / n as f64;
            out.push(PathPoint {
                ms: t + ms * s,
                x: (f64::from(a.0) + f64::from(b.0 - a.0) * s).round() as i32,
                y: (f64::from(a.1) + f64::from(b.1 - a.1) * s).round() as i32,
            });
        }
        t += ms;
    }
    out
}

/// Points along a quadratic curve from `a` to `b` bowed through `c`, `n` segments.
pub fn curve(a: (i32, i32), c: (i32, i32), b: (i32, i32), n: usize) -> Vec<(i32, i32)> {
    let n = n.max(1);
    (0..=n)
        .map(|i| {
            let s = i as f64 / n as f64;
            let u = 1.0 - s;
            let p = |a: i32, c: i32, b: i32| {
                (u * u * f64::from(a) + 2.0 * u * s * f64::from(c) + s * s * f64::from(b)).round()
                    as i32
            };
            (p(a.0, c.0, b.0), p(a.1, c.1, b.1))
        })
        .collect()
}

// ---------- Crops ----------

/// The part of `monitor` a take keeps: `focus` (what the take is about) grown by `margin`
/// on every side, held inside the monitor, with even sides (the video encoder's need).
/// `None` when nothing of it lies on the monitor.
pub fn crop_of(focus: Rect, margin: i32, monitor: Rect) -> Option<Rect> {
    let grown = Rect {
        left: (focus.left - margin).max(monitor.left),
        top: (focus.top - margin).max(monitor.top),
        right: (focus.right + margin).min(monitor.right),
        bottom: (focus.bottom + margin).min(monitor.bottom),
    };
    let (w, h) = (grown.right - grown.left, grown.bottom - grown.top);
    if w < 2 || h < 2 {
        return None;
    }
    Some(Rect {
        right: grown.left + (w & !1),
        bottom: grown.top + (h & !1),
        ..grown
    })
}

/// The union of `rects` (none: `None`).
pub fn union(rects: &[Rect]) -> Option<Rect> {
    let first = *rects.first()?;
    Some(rects.iter().fold(first, |u, r| Rect {
        left: u.left.min(r.left),
        top: u.top.min(r.top),
        right: u.right.max(r.right),
        bottom: u.bottom.max(r.bottom),
    }))
}

/// The output folder's default name for a run on `date` (`YYYY-MM-DD`).
pub fn out_folder_name(date: &str) -> String {
    format!("demo-{date}")
}

/// The demo's settings. Only the zones take lights parts and copies on the first click.
/// The other takes keep Quick markup on for drawing and pinning. The picker copies HEX
/// on click. No auto-save, sound or countdown, and every notice stays on the corner card.
pub fn settings_toml(shots: &std::path::Path, recordings: &std::path::Path, take: Take) -> String {
    let quick_markup = take != Take::Zones;
    let zones = if take == Take::Zones { "parts" } else { "off" };
    format!(
        "{}\
         [shortcuts]\ntake_print_screen = false\nprint_screen_full_screen = false\n\
         take_screenshot_key = true\ntake_record_key = true\n\
         take_text_key = true\ntake_picker_key = true\n\
         [screenshots]\nmode = \"rectangle\"\nquick_markup = {quick_markup}\nauto_save = false\n\
         rectangle_zones = \"{zones}\"\nzones_hint_shown = 3\npins = true\n\
         picker_copy_on_click = true\npicker_copy_format = \"hex\"\ncopied_toast = true\n\
         folder = '{}'\npreview_seconds = 4\nsound = false\nstart_tool = \"select\"\n\
         notification = \"card\"\n\
         [recording]\nenabled = true\nfps = 60\nsystem_sound = false\nmicrophone = false\n\
         pointer = true\ncountdown = false\nfolder = '{}'\nafter_stop = \"review\"\n\
         [text]\nenabled = true\nextractor_auto_copy = true\n",
        crate::TEST_GENERAL_SETTINGS,
        shots.display(),
        recordings.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn takes_keep_the_run_order_and_refuse_unknown_names() {
        let all = takes_from(None).unwrap();
        assert_eq!(
            all.iter().map(|t| t.name()).collect::<Vec<_>>().join(","),
            "hero,record,clip,editor,settings,extractor,picker,pin,zones"
        );
        assert_eq!(
            takes_from(Some("zones, pin,picker, hero,picker")).unwrap(),
            vec![Take::Hero, Take::Picker, Take::Pin, Take::Zones]
        );
        assert!(takes_from(Some("hero,nope")).is_err());
        assert!(takes_from(Some(",")).is_err());
        for t in Take::ALL {
            assert_eq!(Take::from_name(t.name()), Some(t));
        }
    }

    #[test]
    fn a_path_is_eased_slightly_curved_and_lands_on_target() {
        let (from, to) = ((100, 900), (1300, 300));
        let path = human_path(from, to, None, 1.0);
        let last = path.last().unwrap();
        assert_eq!((last.x, last.y), to);
        // 0.4 to 0.8 s, one point per 8 ms.
        assert!((400.0..=800.0).contains(&last.ms), "{}", last.ms);
        assert!(path.windows(2).all(|w| w[1].ms > w[0].ms));
        assert!(path.iter().all(|p| p.ms - path[0].ms <= last.ms));
        // Eased: the first and last steps are short, the middle ones long.
        let step = |i: usize| {
            let (a, b) = (path[i], path[i + 1]);
            f64::from(b.x - a.x).hypot(f64::from(b.y - a.y))
        };
        let mid = path.len() / 2;
        assert!(step(0) < step(mid) / 4.0, "{} {}", step(0), step(mid));
        assert!(step(path.len() - 2) < step(mid) / 4.0);
        // Curved, a little: the middle point is off the straight line, by under 10 %.
        let p = path[mid];
        let (dx, dy) = (f64::from(to.0 - from.0), f64::from(to.1 - from.1));
        let len = dx.hypot(dy);
        let off = ((f64::from(p.x - from.0) * dy - f64::from(p.y - from.1) * dx) / len).abs();
        assert!(off > 0.01 * len && off < 0.1 * len, "{off}");
        // Short hops are quick, long ones not slower than 0.8 s.
        assert_eq!(move_ms(0.0), 400.0);
        assert_eq!(move_ms(10_000.0), 800.0);
        // A move to where the pointer already is ends there.
        let still = human_path((5, 5), (5, 5), Some(100.0), 1.0);
        assert!(still.iter().all(|p| (p.x, p.y) == (5, 5)));
    }

    #[test]
    fn easing_is_flat_at_both_ends() {
        assert_eq!(ease(0.0), 0.0);
        assert_eq!(ease(1.0), 1.0);
        assert!((ease(0.5) - 0.5).abs() < 1e-12);
        assert!(ease(0.05) < 0.01 && ease(0.95) > 0.99);
    }

    #[test]
    fn a_stroke_goes_through_its_points_at_a_steady_pace() {
        let s = stroke_path(&[(0, 0), (400, 0), (400, 300)], 1000.0);
        assert_eq!((s[0].x, s[0].y, s[0].ms), (0, 0, 0.0));
        let last = s.last().unwrap();
        assert_eq!((last.x, last.y), (400, 300));
        assert!((last.ms - 700.0).abs() < 1.0, "{}", last.ms);
        assert!(s.iter().any(|p| (p.x, p.y) == (400, 0)));
        assert!(stroke_path(&[], 1000.0).is_empty());
        let c = curve((0, 0), (50, 100), (100, 0), 10);
        assert_eq!((c[0], c[10]), ((0, 0), (100, 0)));
        assert_eq!(c[5], (50, 50));
    }

    #[test]
    fn a_crop_grows_by_its_margin_inside_the_monitor_with_even_sides() {
        let m = r(0, 0, 3840, 2160);
        assert_eq!(
            crop_of(r(100, 200, 501, 400), 40, m),
            Some(r(60, 160, 540, 440))
        );
        // Held inside the monitor, then made even.
        assert_eq!(
            crop_of(r(10, 2000, 3835, 2159), 40, m),
            Some(r(0, 1960, 3840, 2160))
        );
        assert_eq!(
            crop_of(r(3800, 0, 3839, 11), 0, m),
            Some(r(3800, 0, 3838, 10))
        );
        assert_eq!(crop_of(r(5000, 0, 5100, 100), 10, m), None);
        assert_eq!(
            union(&[r(0, 0, 10, 10), r(5, -5, 20, 8)]),
            Some(r(0, -5, 20, 10))
        );
        assert_eq!(union(&[]), None);
    }

    #[test]
    fn the_settings_turn_on_what_the_takes_need() {
        let settings = |take| {
            let t = settings_toml(
                std::path::Path::new(r"D:\x\Screenshots"),
                std::path::Path::new(r"D:\x\Recordings"),
                take,
            );
            toml::from_str::<snip_settings::Settings>(&t).unwrap()
        };
        let parsed = settings(Take::Hero);
        assert_eq!(parsed.general.online, snip_settings::Online::Off);
        assert!(parsed.shortcuts.take_screenshot_key && parsed.screenshots.quick_markup);
        assert!(!parsed.recording.countdown);
        assert!(!parsed.recording.microphone);
        assert!(parsed.shortcuts.take_record_key && parsed.shortcuts.take_text_key);
        assert!(parsed.text.enabled && parsed.text.extractor_auto_copy);
        let picker = settings(Take::Picker);
        assert!(picker.shortcuts.take_picker_key && picker.screenshots.picker_copy_on_click);
        assert!(picker.screenshots.copied_toast);
        assert_eq!(
            picker.screenshots.picker_copy_format,
            snip_settings::PickerCopyFormat::Hex
        );
        let pin = settings(Take::Pin);
        assert!(pin.screenshots.pins && pin.screenshots.quick_markup);
        let zones = settings(Take::Zones);
        assert!(!zones.screenshots.quick_markup);
        assert_eq!(
            zones.screenshots.rectangle_zones,
            snip_settings::RectangleZones::Parts
        );
        assert_eq!(out_folder_name("2026-12-05"), "demo-2026-12-05");
    }
}
