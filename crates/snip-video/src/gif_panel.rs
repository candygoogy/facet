//! The clip window's GIF panel the pure part. Ctrl+G or Create GIF opens it under the clip bar's Create GIF button
//! (over the bar in trim mode, where it takes the kept part); a clip (or kept part) longer
//! than 30 s asks first ("Export the first 30 seconds to GIF", Continue or Cancel).
//!
//! The panel holds the choice (Quality High or Low, Width 480, 640 or 800 px; widths over
//! the clip's own are greyed out), the size info and its estimate, and the work running
//! (Export or Copy). The estimate is made once per width, on a worker, for both qualities
//! at once (`estimate_gif_sizes`: Low's frames are half of High's); a newer choice
//! cancels the estimate running, and only the newest estimate job is taken (job ids, as
//! the trim's). The choice lasts while the helper runs (no settings keys).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use snip_geometry::{Rect, Size};
use snip_media::{
    GIF_DEFAULT_QUALITY, GIF_DEFAULT_WIDTH, GIF_MAX_SECONDS, GIF_WIDTHS, GifOptions, GifQuality,
    GifSizes, TICKS_PER_SECOND, TrimRange, gif_size, time_of,
};
use snip_render::{Bar, ControlId, ControlState, GifPanelState, gif_panel};

/// The toast when it cannot be (Facet's, as the spec words it).
pub const GIF_FAILED: &str = "Can\u{2019}t export this";
/// The data folder's folder Copy writes its GIFs into, and how many it keeps.
pub const COPY_FOLDER: &str = "gif";
/// See [`COPY_FOLDER`].
pub const COPIES_KEPT: usize = 3;

/// The quality and width chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GifChoice {
    /// High or Low.
    pub quality: GifQuality,
    /// One of [`GIF_WIDTHS`].
    pub width: u32,
}

impl Default for GifChoice {
    fn default() -> GifChoice {
        GifChoice {
            quality: GIF_DEFAULT_QUALITY,
            width: GIF_DEFAULT_WIDTH,
        }
    }
}

/// The choice made last in this process (0: none yet).
static QUALITY_FPS: AtomicU32 = AtomicU32::new(0);
static WIDTH: AtomicU32 = AtomicU32::new(0);

/// The choice made last while the helper runs, or the defaults.
pub fn remembered() -> GifChoice {
    let d = GifChoice::default();
    let quality = match QUALITY_FPS.load(Ordering::Relaxed) {
        0 => d.quality,
        12 => GifQuality::Low,
        _ => GifQuality::High,
    };
    let width = match WIDTH.load(Ordering::Relaxed) {
        0 => d.width,
        w => w,
    };
    GifChoice { quality, width }
}

/// Keeps `c` for the next panel while the helper runs.
pub fn remember(c: GifChoice) {
    QUALITY_FPS.store(u32::from(c.quality.fps()), Ordering::Relaxed);
    WIDTH.store(c.width, Ordering::Relaxed);
}

/// Whether width `width` can be chosen for a clip `source_w` pixels wide: not wider than
/// the clip, but for the narrowest, which is always there (the GIF keeps the clip's own
/// width then).
pub fn width_allowed(width: u32, source_w: u32) -> bool {
    width <= source_w || width == GIF_WIDTHS[0]
}

/// `wanted` if it can be chosen for a clip `source_w` wide, else the widest that can.
pub fn width_for(wanted: u32, source_w: u32) -> u32 {
    if GIF_WIDTHS.contains(&wanted) && width_allowed(wanted, source_w) {
        return wanted;
    }
    GIF_WIDTHS
        .into_iter()
        .rev()
        .find(|&w| width_allowed(w, source_w))
        .unwrap_or(GIF_WIDTHS[0])
}

/// Whether `frames` frames at `fps` last longer than a GIF may ([`GIF_MAX_SECONDS`]).
pub fn too_long_for_gif(frames: u64, fps: u8) -> bool {
    time_of(frames, fps) > i64::from(GIF_MAX_SECONDS) * TICKS_PER_SECOND
}

/// The seconds the size info shows for `frames` frames at `fps`: rounded, at least 1, at
/// most [`GIF_MAX_SECONDS`].
pub fn gif_seconds(frames: u64, fps: u8) -> u32 {
    let t = time_of(frames, fps);
    let s = (t + TICKS_PER_SECOND / 2) / TICKS_PER_SECOND;
    u32::try_from(s)
        .unwrap_or(u32::MAX)
        .clamp(1, GIF_MAX_SECONDS)
}

/// The size estimate running on a worker.
#[derive(Debug, Clone)]
pub struct EstimateJob {
    /// Its number: only the newest job's result is taken.
    pub id: u64,
    /// The width it estimates (both qualities).
    pub width: u32,
    /// Set to stop it.
    pub cancel: Arc<AtomicBool>,
}

/// Export or Copy running on a worker.
#[derive(Debug, Clone)]
pub struct GifWork {
    /// Its number.
    pub id: u64,
    /// Copy (`true`) or Export.
    pub copying: bool,
    /// How far, in percent; `None` while Export's Save dialog is open.
    pub percent: Option<u8>,
    /// Set to stop it (it leaves no file).
    pub cancel: Arc<AtomicBool>,
}

/// The GIF panel of one clip window.
#[derive(Debug, Clone)]
pub struct GifPanel {
    /// The too-long dialog shows (the panel comes after Continue).
    pub asking: bool,
    /// The quality and width chosen.
    pub choice: GifChoice,
    /// The clip's picture size.
    pub source: Size,
    /// The frames the GIF takes from (trim mode's kept part), or the whole clip.
    pub range: Option<TrimRange>,
    /// How long the GIF runs, in seconds.
    pub seconds: u32,
    /// The estimates made, per width.
    sizes: Vec<(u32, GifSizes)>,
    /// The widths whose estimate failed: "Size unknown", not tried again.
    failed: Vec<u32>,
    estimate: Option<EstimateJob>,
    /// Export or Copy running.
    pub work: Option<GifWork>,
}

impl GifPanel {
    /// The panel for a clip of `frames` frames at `fps` and of picture size `source`
    /// (`range`: trim mode's kept part), with the choice `choice` (the width held to the
    /// clip's). It asks first when what it takes from is longer than 30 s.
    pub fn open(
        source: Size,
        fps: u8,
        frames: u64,
        range: Option<TrimRange>,
        choice: GifChoice,
    ) -> GifPanel {
        let count = range.map_or(frames, |r| r.last.saturating_sub(r.first) + 1);
        GifPanel {
            asking: too_long_for_gif(count, fps),
            choice: GifChoice {
                width: width_for(choice.width, source.w),
                ..choice
            },
            source,
            range,
            seconds: gif_seconds(count, fps),
            sizes: Vec::new(),
            failed: Vec::new(),
            estimate: None,
            work: None,
        }
    }

    /// The too-long dialog's answer: Continue (`go_on`) shows the panel, for the first
    /// 30 seconds; Cancel closes everything (`None`).
    pub fn answer(mut self, go_on: bool) -> Option<GifPanel> {
        if !go_on {
            self.stop_estimate();
            return None;
        }
        self.asking = false;
        Some(self)
    }

    /// Whether Export or Copy runs (or Export's dialog is open).
    pub fn working(&self) -> bool {
        self.work.is_some()
    }

    /// Quality `q` chosen; false when nothing changed (or work runs).
    pub fn set_quality(&mut self, q: GifQuality) -> bool {
        if self.working() || self.choice.quality == q {
            return false;
        }
        self.choice.quality = q;
        true
    }

    /// Width `w` chosen; false when nothing changed, it cannot be chosen, or work runs.
    pub fn set_width(&mut self, w: u32) -> bool {
        if self.working()
            || self.choice.width == w
            || !GIF_WIDTHS.contains(&w)
            || !width_allowed(w, self.source.w)
        {
            return false;
        }
        self.choice.width = w;
        true
    }

    /// The estimate the panel needs now, if a new one must start (numbered `next_id()`):
    /// none while it asks or works, or when the chosen width's is made or being made. One
    /// running for another width is cancelled.
    pub fn wanted_estimate(&mut self, next_id: impl FnOnce() -> u64) -> Option<EstimateJob> {
        if self.asking || self.working() {
            return None;
        }
        let width = self.choice.width;
        if self.sizes.iter().any(|(w, _)| *w == width) || self.failed.contains(&width) {
            self.stop_estimate();
            return None;
        }
        if self.estimate.as_ref().is_some_and(|j| j.width == width) {
            return None;
        }
        self.stop_estimate();
        let job = EstimateJob {
            id: next_id(),
            width,
            cancel: Arc::new(AtomicBool::new(false)),
        };
        self.estimate = Some(job.clone());
        Some(job)
    }

    /// Estimate job `id` ended with `sizes` (`None`: cancelled or failed). Only the newest
    /// job's result is taken (a cancelled one is no longer the newest): without sizes its
    /// width's size is unknown. True when the size shown changed.
    pub fn estimated(&mut self, id: u64, sizes: Option<GifSizes>) -> bool {
        let Some(job) = self.estimate.take_if(|j| j.id == id) else {
            return false;
        };
        let Some(s) = sizes else {
            self.failed.push(job.width);
            return job.width == self.choice.width;
        };
        self.sizes.retain(|(w, _)| *w != job.width);
        self.sizes.push((job.width, s));
        job.width == self.choice.width
    }

    /// The estimate `sizes` for width `width`, made before (for this clip and range).
    pub fn seed(&mut self, width: u32, sizes: GifSizes) {
        self.sizes.retain(|(w, _)| *w != width);
        self.sizes.push((width, sizes));
    }

    /// The estimate running, if any.
    pub fn estimating(&self) -> Option<&EstimateJob> {
        self.estimate.as_ref()
    }

    /// The estimate running stops and is forgotten.
    pub fn stop_estimate(&mut self) {
        if let Some(j) = self.estimate.take() {
            j.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// The estimated size of the GIF chosen, once made.
    pub fn bytes(&self) -> Option<u64> {
        let (_, s) = self.sizes.iter().find(|(w, _)| *w == self.choice.width)?;
        Some(match self.choice.quality {
            GifQuality::High => s.high,
            GifQuality::Low => s.low,
        })
    }

    /// Whether the chosen width's size could not be estimated ("Size unknown").
    pub fn size_unknown(&self) -> bool {
        self.bytes().is_none() && self.failed.contains(&self.choice.width)
    }

    /// Whether the size info shows its last item settled: the size, or "Size unknown".
    pub fn size_settled(&self) -> bool {
        self.bytes().is_some() || self.size_unknown()
    }

    /// How the GIF is made.
    pub fn options(&self) -> GifOptions {
        GifOptions {
            quality: self.choice.quality,
            width: self.choice.width,
            max_seconds: GIF_MAX_SECONDS,
        }
    }

    /// Export (`copying` false; its dialog opens first) or Copy starts as job `id`: the
    /// estimate stops meanwhile. Its cancel flag.
    pub fn start_work(&mut self, id: u64, copying: bool) -> Arc<AtomicBool> {
        self.stop_estimate();
        let cancel = Arc::new(AtomicBool::new(false));
        self.work = Some(GifWork {
            id,
            copying,
            percent: copying.then_some(0),
            cancel: Arc::clone(&cancel),
        });
        cancel
    }

    /// Job `id` has done `percent`; true when what shows changed.
    pub fn work_progress(&mut self, id: u64, percent: u8) -> bool {
        match self.work.as_mut() {
            Some(w) if w.id == id && w.percent != Some(percent) => {
                w.percent = Some(percent);
                true
            }
            _ => false,
        }
    }

    /// Job `id` has ended: it is no longer the panel's (`None` if it was not its own).
    pub fn work_ended(&mut self, id: u64) -> Option<GifWork> {
        self.work.take_if(|w| w.id == id)
    }

    /// Esc asks unfinished work to stop. True if there was some.
    pub fn cancel_work(&mut self) -> bool {
        match self.work.take() {
            Some(w) => {
                w.cancel.store(true, Ordering::Relaxed);
                true
            }
            None => false,
        }
    }

    /// What the panel shows, with its cross-fades at `size_fade` and `work_fade`.
    pub fn view(&self, size_fade: f32, work_fade: f32) -> GifPanelState {
        GifPanelState {
            quality: self.choice.quality.fps(),
            width: self.choice.width,
            seconds: self.seconds,
            size: gif_size(self.source, self.choice.width),
            bytes: self.bytes(),
            size_unknown: self.size_unknown(),
            progress: self
                .work
                .as_ref()
                .and_then(|w| w.percent.map(|p| (w.copying, p))),
            size_fade,
            size_was: None,
            dims_fade: 1.0,
            size_was_opacity: 1.0,
            work_fade,
        }
    }
}

/// The panel's controls for `state` over `anchor` (Create GIF, or the clip bar in trim
/// mode): the widths wider than the clip (`source_w`) disabled.
pub fn panel_bar(anchor: Rect, scale: u32, state: &GifPanelState, source_w: u32) -> Bar {
    let mut bar = gif_panel(anchor, scale, state);
    for c in &mut bar.controls {
        if let ControlId::GifWidth(w) = c.id
            && !width_allowed(w, source_w)
            && c.state != ControlState::Checked
        {
            c.state = ControlState::Disabled;
        }
    }
    bar
}

/// The GIF's name for `clip`: its name with ".gif" ("Recording.gif" without one).
pub fn gif_name(clip: &Path) -> String {
    let stem = clip
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| crate::clip_window::SUGGESTED_NAME.to_owned());
    format!("{stem}.gif")
}

/// Where Copy writes the GIF of `clip`: [`gif_name`] in `folder`.
pub fn copy_path(folder: &Path, clip: &Path) -> PathBuf {
    folder.join(gif_name(clip))
}

/// Removes all but the newest `keep` GIFs in `folder` (by their last change). `written`, the
/// one just made, always stays and is one of them: the clock may have been set back since
/// the others were written.
pub fn keep_newest(folder: &Path, keep: usize, written: &Path) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    let mut gifs: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .filter(|e| Some(e.file_name().as_os_str()) != written.file_name())
        .filter(|e| {
            e.path()
                .extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("gif"))
        })
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    gifs.sort_by_key(|g| std::cmp::Reverse(g.0));
    for (_, p) in gifs.into_iter().skip(keep.saturating_sub(1)) {
        let _ = std::fs::remove_file(p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FHD: Size = Size { w: 1920, h: 1080 };

    fn panel(size: Size) -> GifPanel {
        GifPanel::open(size, 60, 600, None, GifChoice::default())
    }

    fn estimate_ids() -> impl FnMut() -> u64 {
        let mut next = 0;
        move || {
            next += 1;
            next
        }
    }

    fn sizes(high: u64) -> GifSizes {
        GifSizes {
            high,
            low: high / 2,
        }
    }

    fn width_states(view: &GifPanelState, width: u32) -> Vec<(u32, ControlState)> {
        let anchor = Rect {
            left: 400,
            top: 500,
            right: 480,
            bottom: 536,
        };
        panel_bar(anchor, 100, view, width)
            .controls
            .iter()
            .filter_map(|c| match c.id {
                ControlId::GifWidth(w) => Some((w, c.state)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_gif_panel_fits_the_shortest_clip_window() {
        use snip_render::{Backdrop, Backend, ClipLook, Motion, Renderer, paint_gif_panel};

        let renderer = Renderer::new(Backend::Software).unwrap();
        let view = panel(FHD).view(1.0, 0.0);
        for scale in [100, 125, 150, 175, 200, 250, 300] {
            let px = |dip| snip_geometry::dip_to_px(dip, scale);
            let client = crate::clip_window::client_for(
                Size { w: 240, h: 48 },
                Size { w: 1920, h: 1080 },
                scale,
            );
            let anchor = crate::clip_window::clip_layout(client, scale).bar;
            let bar = panel_bar(anchor, scale, &view, FHD.w);
            let mut target = renderer.offscreen(client).unwrap();
            let mut p = target.begin().unwrap();
            p.clear([0x20, 0x20, 0x20, 0xff]);
            paint_gif_panel(
                &mut p,
                &bar,
                &view,
                &ClipLook {
                    dark: true,
                    accent: [0xff, 0xcc, 0x33, 0xff],
                    focus: Some(ControlId::GifHigh),
                    motion: &Motion::SETTLED,
                    backdrop: &Backdrop::new(0.0),
                    behind: None,
                },
            );
            p.finish().unwrap();
            let image = target.read_back().unwrap();
            assert!(bar.rect.top >= px(4.0), "{scale}%: {:?}", bar.rect);
            assert!(bar.rect.bottom < anchor.top);
            for c in &bar.controls {
                assert_eq!(c.rect.intersect(&bar.rect), Some(c.rect));
            }
            let first = bar.controls[0].rect;
            let ink = |y: i32| {
                (bar.rect.left..bar.rect.right)
                    .any(|x| image.pixel(x as u32, y as u32).is_some_and(|p| p[0] > 160))
            };
            assert!(
                (bar.rect.top..first.top - px(4.0)).any(ink),
                "missing header"
            );
        }
    }

    /// High and 640 by default; a clip 700 px wide greys out 800 and keeps 640; one
    /// 600 px wide greys out 640 and 800 and takes 480.
    #[test]
    fn panel_defaults() {
        let p = panel(FHD);
        assert!(!p.asking);
        assert_eq!(p.choice.quality, GifQuality::High);
        assert_eq!(p.choice.width, 640);
        let v = p.view(1.0, 1.0);
        assert_eq!((v.quality, v.width, v.seconds), (24, 640, 10));
        assert_eq!(v.size, Size { w: 640, h: 360 });
        assert_eq!(v.bytes, None);
        use ControlState::{Checked, Disabled, Normal};
        assert_eq!(
            width_states(&v, FHD.w),
            [(480, Normal), (640, Checked), (800, Normal)]
        );

        let narrow = Size { w: 700, h: 400 };
        let p = panel(narrow);
        assert_eq!(p.choice.width, 640);
        assert_eq!(
            width_states(&p.view(1.0, 1.0), narrow.w),
            [(480, Normal), (640, Checked), (800, Disabled)]
        );

        let small = Size { w: 600, h: 338 };
        let mut p = panel(small);
        assert_eq!(p.choice.width, 480);
        assert!(!p.set_width(800));
        assert_eq!(
            width_states(&p.view(1.0, 1.0), small.w),
            [(480, Checked), (640, Disabled), (800, Disabled)]
        );
    }

    /// A 40 s clip asks first, and estimates nothing meanwhile; Continue shows the panel
    /// for 30 seconds; Cancel closes everything. A trim range of 40 s asks too, one of
    /// 12 s does not.
    #[test]
    fn too_long_asks_first() {
        let mut ids = 0..;
        let mut p = GifPanel::open(FHD, 60, 40 * 60, None, GifChoice::default());
        assert!(p.asking);
        assert!(p.wanted_estimate(|| ids.next().unwrap_or(0)).is_none());
        assert!(p.clone().answer(false).is_none());
        let mut p = p.answer(true).unwrap();
        assert!(!p.asking);
        assert_eq!(p.view(1.0, 1.0).seconds, 30);
        assert!(p.wanted_estimate(|| ids.next().unwrap_or(0)).is_some());

        let kept = TrimRange {
            first: 600,
            last: 600 + 40 * 60 - 1,
        };
        assert!(GifPanel::open(FHD, 60, 60 * 60, Some(kept), GifChoice::default()).asking);
        let kept = TrimRange {
            first: 600,
            last: 600 + 12 * 60 - 1,
        };
        let p = GifPanel::open(FHD, 60, 60 * 60, Some(kept), GifChoice::default());
        assert!(!p.asking);
        assert_eq!(p.seconds, 12);
        // Exactly 30 s is not too long.
        assert!(!GifPanel::open(FHD, 60, 30 * 60, None, GifChoice::default()).asking);
    }

    /// A failed estimate says "Size unknown" for its width (not "…" forever) and is not
    /// tried again; another width still estimates.
    #[test]
    fn a_failed_estimate_shows_size_unknown_for_its_width() {
        let mut id = estimate_ids();
        let mut p = panel(FHD);
        let job = p.wanted_estimate(&mut id).unwrap();
        assert!(!p.view(1.0, 1.0).size_unknown, "\u{2026} while it runs");
        assert!(p.estimated(job.id, None), "what shows changed");
        let v = p.view(1.0, 1.0);
        assert!(v.size_unknown && v.bytes.is_none());
        assert!(p.wanted_estimate(&mut id).is_none(), "not tried again");
        assert!(p.set_width(800));
        assert!(!p.size_unknown());
        assert!(p.wanted_estimate(&mut id).is_some());
    }

    /// A new width cancels the estimate running; its late result never shows over the
    /// newer one. A quality change needs no new estimate (one per width, both qualities).
    #[test]
    fn a_stale_estimate_never_shows() {
        let mut id = estimate_ids();
        let mut p = panel(FHD);
        let first = p.wanted_estimate(&mut id).unwrap();
        assert_eq!(first.width, 640);
        // Asked again for the same width: the one running goes on.
        assert!(p.wanted_estimate(&mut id).is_none());
        assert!(p.set_width(800));
        let second = p.wanted_estimate(&mut id).unwrap();
        assert!(
            first.cancel.load(Ordering::Relaxed),
            "the stale one is cancelled"
        );
        assert_eq!(second.width, 800);
        // The old job's result comes late: not taken.
        assert!(!p.estimated(first.id, Some(sizes(1000))));
        assert_eq!(p.bytes(), None);
        assert!(p.estimated(second.id, Some(sizes(4000))));
        assert_eq!(p.bytes(), Some(4000));
        assert!(p.set_quality(GifQuality::Low));
        assert_eq!(p.bytes(), Some(2000));
        assert!(p.wanted_estimate(&mut id).is_none(), "no second decode");
        // Back to 640: made again (the first was cancelled), its result shows.
        assert!(p.set_width(640));
        let third = p.wanted_estimate(&mut id).unwrap();
        assert!(p.estimated(third.id, Some(sizes(3000))));
        assert_eq!(p.bytes(), Some(1500));
        // Work running stops the estimate; a cancelled work leaves the panel as it was.
        assert!(p.set_width(800));
        assert_eq!(p.bytes(), Some(2000));
        let cancel = p.start_work(9, true);
        assert!(!p.set_width(640));
        assert!(p.cancel_work());
        assert!(cancel.load(Ordering::Relaxed));
        assert!(p.work_ended(9).is_none());
    }

    /// The clock was set back since the earlier copies, so the GIF just written looks the
    /// oldest: it stays, with the newest two of the others.
    #[test]
    fn keep_newest_never_removes_the_gif_just_written() {
        let dir = Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../target/tmp/snip-video"
        ))
        .join(format!("gif-keep-written-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ahead = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
        for (i, name) in ["a.gif", "b.gif", "c.gif"].iter().enumerate() {
            let f = std::fs::File::create(dir.join(name)).unwrap();
            f.set_modified(ahead + std::time::Duration::from_secs(i as u64))
                .unwrap();
        }
        let written = dir.join("Clip.gif");
        std::fs::write(&written, b"GIF89a").unwrap();
        keep_newest(&dir, COPIES_KEPT, &written);
        let left = ["a.gif", "b.gif", "c.gif", "Clip.gif"].map(|n| dir.join(n).exists());
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(left, [false, true, true, true]);
    }

    /// Of six GIFs, the newest three stay; other files are left alone.
    #[test]
    fn keep_newest_keeps_the_newest_gifs() {
        let dir = Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../target/tmp/snip-video"
        ))
        .join(format!("gif-keep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(std::fs::create_dir_all(&dir).is_ok());
        let start = std::time::SystemTime::now() - std::time::Duration::from_secs(600);
        let names = ["a.gif", "b.GIF", "c.gif", "d.gif", "e.gif", "f.gif"];
        for (i, n) in names.iter().enumerate() {
            let p = dir.join(n);
            let f = std::fs::File::create(&p);
            assert!(f.is_ok());
            if let Ok(f) = f {
                let at = start + std::time::Duration::from_secs(60 * i as u64);
                assert!(f.set_modified(at).is_ok());
            }
        }
        let other = dir.join("notes.txt");
        assert!(std::fs::write(&other, b"x").is_ok());
        keep_newest(&dir, COPIES_KEPT, &dir.join("f.gif"));
        let left: Vec<bool> = names.iter().map(|n| dir.join(n).exists()).collect();
        let other_left = other.exists();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(left, [false, false, false, true, true, true]);
        assert!(other_left);
    }
}
