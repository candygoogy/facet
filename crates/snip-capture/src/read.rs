//! Reading a selection back from the frozen screen.
//!
//! [`start_read`] has the graphics card copy the selection into staging textures and returns
//! at once; [`Readback::poll`] takes the pixels once the card has made them, never waiting, so
//! the thread that renders goes on painting meanwhile. [`read_region`] does both and waits.
//! A large picture is copied out of the mapped textures on the copy thread
//! ([`snip_win::copy_off_thread`]): the thread that renders only maps and unmaps them. A
//! [`Tap`] gets the same pixels written straight into its own block (the clipboard's), before
//! the picture is copied.

use std::mem::MaybeUninit;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use snip_geometry::{Bitmap, ClosedPath, Rect, Region, Size, luma_bgra};
use snip_win::{CopyJob, Taken, Wake, background_off_thread, copy_off_thread, split};

use crate::freeze::{Mapped, MappedRows, Staged};
use crate::{CaptureError, Frozen};

/// From this many bytes on (a picture of about 512 x 512 pixels) a read back is copied on the
/// copy thread; a smaller one is copied at once, where handing it over would cost a turn of
/// the loop for a copy of a fraction of a millisecond.
pub const OFF_THREAD_MIN: usize = 1 << 20;

/// Rows copied between two looks at whether the copy is still wanted.
const BAND: usize = 64;

/// A selection read back from the frozen screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    /// As [`read_region`] returns it.
    pub bitmap: Bitmap,
    /// Every pixel is black, as [`is_all_black`] tells (found while copying).
    pub all_black: bool,
}

/// Where the pixels of a read back go as well, written straight from the mapped textures
/// before the picture is copied ([`Readback::tap`]): the clipboard's block, which can then
/// be placed while the picture is still being copied. Only a read back copied on the copy
/// thread (from [`OFF_THREAD_MIN`] bytes) writes them: on the thread that renders they
/// would be a second pass there, and a small picture gains nothing.
pub trait Tap: Send {
    /// Where the picture's rows go: bottom-up (a DIB's order), `4 * size.w` bytes each,
    /// `size.h` of them, BGRA made opaque; what no monitor covers is zero, and so is what
    /// lies outside a freeform shape. `None` when there
    /// is nowhere to write them. Asked once, on the thread that copies; the block stays
    /// where it is until [`Tap::done`].
    fn rows(&mut self, size: Size) -> Option<&mut [u8]>;
    /// Every row is written (`true`), or the copy gave up or does not write them (`false`).
    /// Called once, before the picture is copied (on the copy thread when written).
    fn done(self: Box<Self>, written: bool);
}

/// A selection on its way back from the graphics card ([`start_read`]).
///
/// Holds its own staging textures: the [`Frozen`] it came from may be dropped meanwhile.
/// Use it on the thread that renders with the device, like [`Frozen`]. Dropping it while
/// the copy thread copies its pixels stops that copy and waits for it (a fraction of a
/// millisecond) before the textures are unmapped.
pub struct Readback {
    bounds: Rect,
    region: Region,
    /// Each monitor's part of the selection not taken yet, and where the card copies it.
    parts: Vec<(Rect, Staged)>,
    /// Parts mapped for the copy thread: they stay mapped until it is done with them.
    mapped: Vec<(Rect, Mapped)>,
    /// The copy thread copying `mapped` into the picture.
    copy: Option<CopyJob<Option<Picture>>>,
    /// Gets the pixels first ([`Readback::tap`]).
    tap: Option<Box<dyn Tap>>,
    /// Called once the copy thread is done ([`Readback::wake_with`]).
    wake: Option<Wake>,
    /// Allocated lazily when the first part maps so `start_read` never zero-faults a 4K buffer
    /// on the UI thread before the GPU finishes copying.
    out: Option<Bitmap>,
    /// A pixel taken so far is not black.
    lit: bool,
}

/// Has the graphics card copy the pixels under `region` out of `frozen`, and returns without
/// waiting for it. [`Readback::poll`] takes the pixels.
pub fn start_read(frozen: &Frozen, region: &Region) -> Result<Readback, CaptureError> {
    let bounds = match region {
        Region::Rect(r) => *r,
        Region::Path(p) => p.bounds(),
    };
    let mut parts = Vec::new();
    for (monitor, texture) in frozen.parts() {
        let Some(part) = monitor.intersect(&bounds) else {
            continue;
        };
        if let Some(staged) = frozen.stage_part(texture, monitor, part)? {
            parts.push((part, staged));
        }
    }
    frozen.flush();
    Ok(Readback {
        bounds,
        region: region.clone(),
        parts,
        mapped: Vec::new(),
        copy: None,
        tap: None,
        wake: None,
        out: None,
        lit: false,
    })
}

impl Readback {
    /// Whether the picture is copied on the copy thread (from [`OFF_THREAD_MIN`] bytes), so
    /// that a [`Tap`] and a wake ([`Readback::wake_with`]) have a use; a smaller one is copied
    /// on the thread that polls.
    pub fn off_thread(&self) -> bool {
        byte_len(self.bounds) >= OFF_THREAD_MIN
    }

    /// Has `wake` called on the copy thread once it has copied the picture (or given up), so
    /// the thread waiting for it can sleep until then instead of looking again and again.
    pub fn wake_with(&mut self, wake: Wake) {
        self.wake = Some(wake);
    }

    /// Has `tap` get the pixels too, written straight from the mapped textures before the
    /// picture is copied. For a freeform, its rows are cut to the shape as the picture is
    /// (transparent outside) before it is told they are written.
    pub fn tap(&mut self, tap: Box<dyn Tap>) {
        self.tap = Some(tap);
    }

    /// The picture once the graphics card has copied every part (and, for a large one, the
    /// copy thread has copied it out), else `None` (ask again on a later turn). Never waits.
    /// Once it has returned the picture, the readback is spent.
    pub fn poll(&mut self) -> Result<Option<Picture>, CaptureError> {
        self.step(false)
    }

    /// The picture, waiting for the graphics card if it is not done yet. Spends the readback
    /// as [`Readback::poll`] does.
    pub fn wait(&mut self) -> Result<Picture, CaptureError> {
        self.step(true)?.ok_or(CaptureError::Unsupported)
    }

    /// Whether the copy thread is copying the pixels out now.
    pub fn copying(&self) -> bool {
        self.copy.is_some()
    }

    fn step(&mut self, wait: bool) -> Result<Option<Picture>, CaptureError> {
        if let Some(mut copy) = self.copy.take() {
            let got = if wait {
                copy.wait().flatten()
            } else {
                match copy.try_take() {
                    Taken::Running => {
                        self.copy = Some(copy);
                        return Ok(None);
                    }
                    Taken::Done(picture) => picture,
                    Taken::Lost => None,
                }
            };
            // The copy thread is done with them.
            self.mapped.clear();
            return got.map(Some).ok_or(CaptureError::Unsupported);
        }
        if !wait && self.out.is_none() && byte_len(self.bounds) >= OFF_THREAD_MIN {
            return self.hand_over();
        }
        // Copied on this thread: no tap (see `Tap`).
        if let Some(tap) = self.tap.take() {
            tap.done(false);
        }
        // Parts mapped for a copy thread that was not asked after all (a wait came first).
        for (part, mapped) in std::mem::take(&mut self.mapped) {
            self.paste_part(part, mapped.data(), mapped.pitch());
        }
        while let Some((part, staged)) = self.parts.last() {
            let part = *part;
            let Some(mapped) = staged.map(wait)? else {
                return Ok(None);
            };
            self.paste_part(part, mapped.data(), mapped.pitch());
            drop(mapped);
            self.parts.pop();
        }
        Ok(Some(finish(
            self.bounds,
            &self.region,
            self.out.take(),
            self.lit,
        )))
    }

    /// Copies one part's rows into the picture, on this thread.
    fn paste_part(&mut self, part: Rect, data: &[u8], pitch: usize) {
        let bounds = self.bounds;
        let lit = if self.out.is_none() && part == bounds {
            paste_direct(bounds, data, pitch, &never).map(|(bitmap, lit)| {
                self.out = Some(bitmap);
                lit
            })
        } else {
            let dst = self.out.get_or_insert_with(|| Bitmap::new(bounds.size()));
            paste(dst, bounds, part, data, pitch, &never)
        };
        self.lit |= lit.unwrap_or(false);
    }

    /// Maps every part the graphics card is done with; once all are, hands them to the copy
    /// thread. Never waits.
    fn hand_over(&mut self) -> Result<Option<Picture>, CaptureError> {
        while let Some((_, staged)) = self.parts.last() {
            let Some(mapped) = staged.map(false)? else {
                return Ok(None);
            };
            if let Some((part, _)) = self.parts.pop() {
                self.mapped.push((part, mapped));
            }
        }
        if self.mapped.is_empty() {
            if let Some(tap) = self.tap.take() {
                tap.done(false);
            }
            return Ok(Some(finish(self.bounds, &self.region, None, false)));
        }
        let parts: Vec<(Rect, MappedRows)> =
            self.mapped.iter().map(|(p, m)| (*p, m.rows())).collect();
        let (bounds, region, tap) = (self.bounds, self.region.clone(), self.tap.take());
        self.copy = Some(copy_off_thread(
            move |stop: &AtomicBool| {
                // SAFETY: the readback keeps every part mapped until this job has ended:
                // `step` unmaps them only once the job's result is in, and dropping the
                // readback stops the job and waits for it first.
                let parts: Vec<Part<'_>> = parts
                    .iter()
                    .map(|(part, rows)| (*part, unsafe { rows.data() }, rows.pitch()))
                    .collect();
                assemble_split(bounds, &region, &parts, tap, &|| {
                    stop.load(Ordering::Acquire)
                })
            },
            self.wake.clone(),
        ));
        // The job may be done already (it ran here when the copy thread could not).
        self.step(false)
    }
}

impl Drop for Readback {
    fn drop(&mut self) {
        // The copy thread first lets go of the mapped parts, then they unmap as they drop.
        if let Some(copy) = self.copy.take() {
            copy.stop();
        }
    }
}

/// Bytes of a BGRA picture covering `r`.
fn byte_len(r: Rect) -> usize {
    let s = r.size();
    (s.w as usize)
        .saturating_mul(s.h as usize)
        .saturating_mul(4)
}

fn never() -> bool {
    false
}

/// A monitor's part of the selection, its mapped rows and their pitch.
type Part<'a> = (Rect, &'a [u8], usize);

/// Memory several threads write disjoint rows of.
#[derive(Clone, Copy)]
struct Rows(*mut u8);

// SAFETY: a plain address; [`assemble_split`] has each row written by one task only, and
// reads none of it before every task has ended.
unsafe impl Send for Rows {}
// SAFETY: as above.
unsafe impl Sync for Rows {}

/// [`assemble`] shared among the copy thread and the helper threads ([`snip_win::split`]):
/// the tap's rows first, band by band, then the picture's. A copy into fresh memory is
/// bound by its page faults, which the threads take in parallel. The tap is told as soon as
/// its last band is written, while the picture's bands are still being copied.
fn assemble_split(
    bounds: Rect,
    region: &Region,
    parts: &[Part<'_>],
    tap: Option<Box<dyn Tap>>,
    stop: &(dyn Fn() -> bool + Sync),
) -> Option<Picture> {
    let size = bounds.size();
    let (w, h) = (size.w as usize, size.h as usize);
    let row = w * 4;
    let total = row.checked_mul(h)?;
    let gaps = leaves_gaps(bounds, parts);
    // The tap's rows, if it has room for them. A shape whose bounds are not the picture's
    // (never read back so) could not be cut out of them.
    let mut tap = tap;
    if let Region::Path(path) = region
        && path.bounds().size() != size
        && let Some(tap) = tap.take()
    {
        tap.done(false);
    }
    let tap_rows = tap
        .as_mut()
        .and_then(|t| t.rows(size))
        .filter(|rows| rows.len() >= total)
        .map(|rows| Rows(rows.as_mut_ptr()));
    let tap = Mutex::new(tap);
    let mut bgra: Vec<u8> = Vec::with_capacity(total);
    let out = Rows(bgra.as_mut_ptr());
    let bands = h.div_ceil(BAND);
    let tap_bands = if tap_rows.is_some() { bands } else { 0 };
    let tap_left = AtomicUsize::new(tap_bands);
    let lit = AtomicBool::new(false);
    let stopped = AtomicBool::new(false);
    let all = split(tap_bands + bands, &|i| {
        if stopped.load(Ordering::Relaxed) || stop() {
            stopped.store(true, Ordering::Relaxed);
            return;
        }
        let (target, band, bottom_up) = match tap_rows {
            Some(rows) if i < tap_bands => (rows, i, true),
            _ => (out, i - tap_bands, false),
        };
        let ys = band * BAND..((band + 1) * BAND).min(h);
        // SAFETY: band `band` of `target` is written by this task alone, inside the
        // `total` bytes both targets hold; nothing reads them before `split` returns.
        let band_lit = unsafe { write_rows(bounds, parts, target, ys, bottom_up, gaps) };
        if bottom_up {
            if tap_left.fetch_sub(1, Ordering::AcqRel) == 1
                && let Some(tap) = tap.lock().ok().and_then(|mut t| t.take())
            {
                if let Region::Path(path) = region {
                    // SAFETY: this was the last band of the tap's `total` bytes: every task
                    // that writes them has ended, and nothing reads them before `done`.
                    let rows = unsafe { std::slice::from_raw_parts_mut(target.0, total) };
                    clear_outside_bottom_up(path, rows);
                }
                tap.done(true);
            }
        } else if band_lit {
            lit.store(true, Ordering::Relaxed);
        }
    });
    // Not written after all (stopped, a task failed, or no room).
    if let Some(tap) = tap.into_inner().ok().flatten() {
        tap.done(false);
    }
    if !all || stopped.load(Ordering::Relaxed) {
        return None;
    }
    // SAFETY: every band of `bgra`'s `total` bytes was written (`all`, not stopped).
    unsafe { bgra.set_len(total) };
    Some(finish(
        bounds,
        region,
        Some(Bitmap { size, bgra }),
        lit.load(Ordering::Relaxed),
    ))
}

/// Only skip clearing uninitialised rows when every pixel will be written. Disjoint
/// parts inside the bounds can be counted exactly, even across several monitors.
fn leaves_gaps(bounds: Rect, parts: &[Part<'_>]) -> bool {
    if let [(part, ..)] = parts {
        return *part != bounds;
    }
    // The row writer uses signed offsets within the selection.
    if bounds.width() > i32::MAX as u32 || bounds.height() > i32::MAX as u32 {
        return true;
    }
    let area = |r: Rect| u64::from(r.width()) * u64::from(r.height());
    let mut covered = 0;
    for (i, &(part, ..)) in parts.iter().enumerate() {
        if part.intersect(&bounds) != Some(part)
            || parts[..i]
                .iter()
                .any(|(other, ..)| part.intersect(other).is_some())
        {
            return true;
        }
        covered += area(part);
    }
    covered != area(bounds)
}

/// Writes rows `ys` of the picture of `bounds` (counted from its top) from `parts` into
/// `out`, which holds the whole picture, opaque as [`paste`] makes them; `bottom_up` as a
/// DIB has them. With `gaps`, what no part covers is written as zero. Rows are written in
/// the order they lie in `out`, which faults fresh pages in fastest. For the picture
/// (top-down), returns whether any copied pixel was non-black.
///
/// # Safety
/// `out` holds `4 * w * h` writable bytes, and no one else uses these rows meanwhile.
unsafe fn write_rows(
    bounds: Rect,
    parts: &[Part<'_>],
    out: Rows,
    ys: std::ops::Range<usize>,
    bottom_up: bool,
    gaps: bool,
) -> bool {
    let (w, h) = (bounds.width() as usize, bounds.height() as usize);
    let row = w * 4;
    let mut lit = false;
    let mut one = |y: usize| {
        let at = if bottom_up { h - 1 - y } else { y } * row;
        // SAFETY: row `y` lies inside the `4 * w * h` bytes (the caller's promise), and only
        // this call writes it.
        let dst = unsafe { std::slice::from_raw_parts_mut(out.0.add(at).cast(), row) };
        if gaps {
            dst.fill(MaybeUninit::new(0));
        }
        let y = bounds.top + y as i32;
        for &(part, data, pitch) in parts {
            if y < part.top || y >= part.bottom {
                continue;
            }
            let (Ok(x), Ok(sy)) = (
                usize::try_from(part.left - bounds.left),
                usize::try_from(y - part.top),
            ) else {
                continue;
            };
            let len = part.width() as usize * 4;
            let from = sy * pitch;
            let Some(dst) = dst.get_mut(x * 4..x * 4 + len) else {
                continue;
            };
            match data.get(from..from + len) {
                // Only the picture needs the black check, and only until a lit pixel
                // is found in this band. The clipboard rows never need the reduction.
                Some(src) if bottom_up || lit => {
                    copy_opaque_row::<false>(dst, src);
                }
                Some(src) => lit = copy_opaque_row::<true>(dst, src) & 0x00ff_ffff != 0,
                // Never left unwritten (a mapping shorter than its rows: not seen).
                None => dst.fill(MaybeUninit::new(0)),
            }
        }
    };
    if bottom_up {
        ys.rev().for_each(&mut one);
    } else {
        ys.for_each(&mut one);
    }
    lit
}

/// The picture of `region` from the pixels copied into `out` (`lit`: one of them is not
/// black).
fn finish(bounds: Rect, region: &Region, out: Option<Bitmap>, lit: bool) -> Picture {
    let mut bitmap = out.unwrap_or_else(|| Bitmap::new(bounds.size()));
    // TODO(F7 observe): Freeform: result outside the shape (here: transparent).
    let all_black = match region {
        Region::Rect(_) => !lit,
        Region::Path(p) => !keep_inside(&mut bitmap, p),
    };
    Picture { bitmap, all_black }
}

/// Compact 1-byte/px luma grid covering a monitor (8.3 MB at 4K instead of 33.2 MB BGRA),
/// used by magnetic edge detection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LumaGrid {
    /// Width and height in pixels.
    pub size: Size,
    /// Row-major BT.709 luma (`size.w * size.h` bytes).
    pub luma: Vec<u8>,
}

impl LumaGrid {
    /// Samples luma at local `(x, y)` inside `self.size`.
    #[inline]
    pub fn sample(&self, x: i32, y: i32) -> Option<u8> {
        let (Ok(ux), Ok(uy)) = (u32::try_from(x), u32::try_from(y)) else {
            return None;
        };
        if ux >= self.size.w || uy >= self.size.h {
            return None;
        }
        let idx = uy as usize * self.size.w as usize + ux as usize;
        self.luma.get(idx).copied()
    }
}

/// Asynchronous 1-byte/px luma readback from [`Frozen`] for magnetic edges
/// ([`start_luma_read`]). Reuses a caller-supplied byte buffer so repeated sessions avoid
/// page-faulting a fresh 8.3 MB allocation. A large one (from [`OFF_THREAD_MIN`] bytes of
/// BGRA) is converted off this thread ([`snip_win::background_off_thread`], never ahead of a
/// capture's read back): the thread that renders only maps and unmaps the staging textures. Dropping it while the copy thread
/// converts stops that pass and waits for it (at most one band of rows) before unmapping.
pub struct LumaReadback {
    bounds: Rect,
    parts: Vec<(Rect, Staged)>,
    /// Parts mapped for the copy thread: they stay mapped until it is done with them.
    mapped: Vec<(Rect, Mapped)>,
    /// The copy thread converting `mapped` into luma, in the buffer it was handed.
    copy: Option<CopyJob<Option<Vec<u8>>>>,
    out: Vec<u8>,
    initialized: bool,
}

/// Starts copying `bounds` from `frozen` into staging textures for 1-byte/px luma
/// extraction without waiting for the GPU or faulting `reuse` up front.
pub fn start_luma_read(
    frozen: &Frozen,
    bounds: Rect,
    reuse: Vec<u8>,
) -> Result<LumaReadback, CaptureError> {
    let mut parts = Vec::new();
    for (monitor, texture) in frozen.parts() {
        let Some(part) = monitor.intersect(&bounds) else {
            continue;
        };
        if let Some(staged) = frozen.stage_part(texture, monitor, part)? {
            parts.push((part, staged));
        }
    }
    frozen.flush();
    Ok(LumaReadback {
        bounds,
        parts,
        mapped: Vec::new(),
        copy: None,
        out: reuse,
        initialized: false,
    })
}

impl LumaReadback {
    /// Takes the luma grid once the GPU copy (and, for a large one, the copy thread's pass)
    /// has finished, else `None` without waiting.
    pub fn poll(&mut self) -> Result<Option<LumaGrid>, CaptureError> {
        self.step(false)
    }

    /// Waits for the GPU copy and returns the luma grid (for deterministic synchronous tests).
    pub fn wait(&mut self) -> Result<LumaGrid, CaptureError> {
        self.step(true)?.ok_or(CaptureError::Unsupported)
    }

    /// Whether the copy thread is converting the pixels now.
    pub fn copying(&self) -> bool {
        self.copy.is_some()
    }

    /// Reclaims the internal byte buffer if this readback is cancelled before completion
    /// (empty while the copy thread had it: that pass is stopped and its buffer let go).
    pub fn into_buffer(mut self) -> Vec<u8> {
        std::mem::take(&mut self.out)
    }

    fn step(&mut self, wait: bool) -> Result<Option<LumaGrid>, CaptureError> {
        let size = self.bounds.size();
        if let Some(mut copy) = self.copy.take() {
            let got = if wait {
                copy.wait().flatten()
            } else {
                match copy.try_take() {
                    Taken::Running => {
                        self.copy = Some(copy);
                        return Ok(None);
                    }
                    Taken::Done(luma) => luma,
                    Taken::Lost => None,
                }
            };
            // The copy thread is done with them.
            self.mapped.clear();
            return got
                .map(|luma| Some(LumaGrid { size, luma }))
                .ok_or(CaptureError::Unsupported);
        }
        if !wait && !self.initialized && byte_len(self.bounds) >= OFF_THREAD_MIN {
            return self.hand_over();
        }
        let len = (size.w as usize).saturating_mul(size.h as usize);
        // Parts mapped for a copy thread that was not asked after all (a wait came first).
        for (part, mapped) in std::mem::take(&mut self.mapped) {
            self.fit(len);
            paste_luma(
                &mut self.out,
                size,
                self.bounds,
                part,
                mapped.data(),
                mapped.pitch(),
                &never,
            );
        }
        while let Some((part, staged)) = self.parts.last() {
            let (part, bounds, initialized, out) =
                (*part, self.bounds, &mut self.initialized, &mut self.out);
            let Some(()) = staged.map_rows(wait, |data, pitch| {
                fit_luma(out, initialized, len);
                paste_luma(out, size, bounds, part, data, pitch, &never);
            })?
            else {
                return Ok(None);
            };
            self.parts.pop();
        }
        if !self.initialized {
            self.out.resize(len, 0);
            self.out.fill(0);
            self.initialized = true;
        }
        let luma = std::mem::take(&mut self.out);
        Ok(Some(LumaGrid { size, luma }))
    }

    /// Sizes the buffer once, before the first part lands in it.
    fn fit(&mut self, len: usize) {
        fit_luma(&mut self.out, &mut self.initialized, len);
    }

    /// Maps every part the graphics card is done with; once all are, hands them and the
    /// buffer to the copy thread. Never waits.
    fn hand_over(&mut self) -> Result<Option<LumaGrid>, CaptureError> {
        while let Some((_, staged)) = self.parts.last() {
            let Some(mapped) = staged.map(false)? else {
                return Ok(None);
            };
            if let Some((part, _)) = self.parts.pop() {
                self.mapped.push((part, mapped));
            }
        }
        let parts: Vec<(Rect, MappedRows)> =
            self.mapped.iter().map(|(p, m)| (*p, m.rows())).collect();
        let bounds = self.bounds;
        let mut out = std::mem::take(&mut self.out);
        self.copy = Some(background_off_thread(
            move |stop: &AtomicBool| {
                let size = bounds.size();
                let len = (size.w as usize).saturating_mul(size.h as usize);
                let stopped = || stop.load(Ordering::Acquire);
                if out.len() != len {
                    out.resize(len, 0);
                }
                if parts.is_empty() {
                    out.fill(0);
                }
                for (part, rows) in &parts {
                    // SAFETY: the readback keeps every part mapped until this job has
                    // ended: `step` unmaps them only once the job's result is in, and
                    // dropping the readback stops the job and waits for it first.
                    let data = unsafe { rows.data() };
                    paste_luma(&mut out, size, bounds, *part, data, rows.pitch(), &stopped)?;
                }
                Some(out)
            },
            None,
        ));
        // The job may be done already (it ran here when the copy thread could not).
        self.step(false)
    }
}

impl Drop for LumaReadback {
    fn drop(&mut self) {
        // The copy thread first lets go of the mapped parts, then they unmap as they drop.
        if let Some(copy) = self.copy.take() {
            copy.stop();
        }
    }
}

/// Sizes `out` for `len` pixels the first time a part lands in it (`initialized`).
fn fit_luma(out: &mut Vec<u8>, initialized: &mut bool, len: usize) {
    if !*initialized {
        if out.len() != len {
            out.resize(len, 0);
        }
        *initialized = true;
    }
}

/// Converts BGRA rows covering `part` (`pitch` bytes apart) directly into 1-byte/px BT.709
/// luma inside `out` (sized for `bounds`). `None` once `stop` says so (looked at every
/// [`BAND`] rows).
fn paste_luma(
    out: &mut [u8],
    size: Size,
    bounds: Rect,
    part: Rect,
    pixels: &[u8],
    pitch: usize,
    stop: &dyn Fn() -> bool,
) -> Option<()> {
    let w = part.width() as usize;
    let row = w * 4;
    let stride = size.w as usize;
    let (Ok(x), Ok(y0)) = (
        usize::try_from(part.left - bounds.left),
        usize::try_from(part.top - bounds.top),
    ) else {
        return Some(());
    };
    if w == 0 || pitch < row {
        return Some(());
    }
    if part == bounds && pitch == row && pixels.len() >= out.len() * 4 {
        let src = &pixels[..out.len() * 4];
        for (dst, src) in out.chunks_mut(BAND * w).zip(src.chunks(BAND * row)) {
            if stop() {
                return None;
            }
            luma_slice(dst, src);
        }
        return Some(());
    }
    for i in 0..part.height() as usize {
        if i % BAND == 0 && stop() {
            return None;
        }
        let start = (y0 + i) * stride + x;
        let (Some(src), Some(dst)) = (
            pixels.get(i * pitch..i * pitch + row),
            out.get_mut(start..start + w),
        ) else {
            break;
        };
        luma_slice(dst, src);
    }
    Some(())
}

/// Converts BGRA pixels in `src` (`4 * dst.len()` bytes) into BT.709 luma bytes in `dst`,
/// matching [`luma_bgra`] bit for bit.
fn luma_slice(dst: &mut [u8], src: &[u8]) {
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: runtime-checked AVX2 support above.
            unsafe { luma_slice_avx2(dst, src) };
            return;
        }
        if std::arch::is_x86_feature_detected!("ssse3") {
            // SAFETY: runtime-checked SSSE3 support above.
            unsafe { luma_slice_ssse3(dst, src) };
            return;
        }
    }
    luma_slice_scalar(dst, src);
}

#[inline]
fn luma_slice_scalar(dst: &mut [u8], src: &[u8]) {
    for (d, s) in dst.iter_mut().zip(src.as_chunks::<4>().0) {
        *d = luma_bgra(*s);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn luma_slice_avx2(dst: &mut [u8], src: &[u8]) {
    use std::arch::x86_64::{
        __m128i, __m256i, _mm_packus_epi16, _mm_storeu_si128, _mm256_add_epi32,
        _mm256_castsi256_si128, _mm256_extracti128_si256, _mm256_hadd_epi32, _mm256_loadu_si256,
        _mm256_madd_epi16, _mm256_packus_epi32, _mm256_permute4x64_epi64, _mm256_set1_epi32,
        _mm256_setr_epi16, _mm256_srli_epi32, _mm256_unpackhi_epi8, _mm256_unpacklo_epi8,
    };

    let n = dst.len().min(src.len() / 4);
    let blocks = n / 16;
    let zero = _mm256_set1_epi32(0);
    let c128 = _mm256_set1_epi32(128);
    // BT.709 weights `[b=19, g=183, r=54, a=0]` matching `snip_geometry::luma_bgra`.
    let weights = _mm256_setr_epi16(
        19, 183, 54, 0, 19, 183, 54, 0, 19, 183, 54, 0, 19, 183, 54, 0,
    );
    let src_ptr = src.as_ptr();
    let dst_ptr = dst.as_mut_ptr();

    for k in 0..blocks {
        // SAFETY: `k < blocks` ensures `k * 64 + 64 <= src.len()` and `k * 16 + 16 <= dst.len()`.
        unsafe {
            let v0 = _mm256_loadu_si256(src_ptr.add(k * 64).cast::<__m256i>());
            let v1 = _mm256_loadu_si256(src_ptr.add(k * 64 + 32).cast::<__m256i>());

            let lo0 = _mm256_madd_epi16(_mm256_unpacklo_epi8(v0, zero), weights);
            let hi0 = _mm256_madd_epi16(_mm256_unpackhi_epi8(v0, zero), weights);
            let y0 = _mm256_srli_epi32(_mm256_add_epi32(_mm256_hadd_epi32(lo0, hi0), c128), 8);

            let lo1 = _mm256_madd_epi16(_mm256_unpacklo_epi8(v1, zero), weights);
            let hi1 = _mm256_madd_epi16(_mm256_unpackhi_epi8(v1, zero), weights);
            let y1 = _mm256_srli_epi32(_mm256_add_epi32(_mm256_hadd_epi32(lo1, hi1), c128), 8);

            let p16 = _mm256_permute4x64_epi64(_mm256_packus_epi32(y0, y1), 0xD8);
            let p8 = _mm_packus_epi16(
                _mm256_castsi256_si128(p16),
                _mm256_extracti128_si256(p16, 1),
            );
            _mm_storeu_si128(dst_ptr.add(k * 16).cast::<__m128i>(), p8);
        }
    }
    luma_slice_scalar(&mut dst[blocks * 16..], &src[blocks * 64..]);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "ssse3")]
unsafe fn luma_slice_ssse3(dst: &mut [u8], src: &[u8]) {
    use std::arch::x86_64::{
        __m128i, _mm_add_epi32, _mm_hadd_epi32, _mm_loadu_si128, _mm_madd_epi16, _mm_packs_epi32,
        _mm_packus_epi16, _mm_set1_epi32, _mm_setr_epi16, _mm_srli_epi32, _mm_storel_epi64,
        _mm_unpackhi_epi8, _mm_unpacklo_epi8,
    };

    let n = dst.len().min(src.len() / 4);
    let blocks = n / 8;
    let zero = _mm_set1_epi32(0);
    let c128 = _mm_set1_epi32(128);
    let weights = _mm_setr_epi16(19, 183, 54, 0, 19, 183, 54, 0);
    let src_ptr = src.as_ptr();
    let dst_ptr = dst.as_mut_ptr();

    for k in 0..blocks {
        // SAFETY: `k < blocks` ensures `k * 32 + 32 <= src.len()` and `k * 8 + 8 <= dst.len()`.
        unsafe {
            let v0 = _mm_loadu_si128(src_ptr.add(k * 32).cast::<__m128i>());
            let v1 = _mm_loadu_si128(src_ptr.add(k * 32 + 16).cast::<__m128i>());

            let lo0 = _mm_madd_epi16(_mm_unpacklo_epi8(v0, zero), weights);
            let hi0 = _mm_madd_epi16(_mm_unpackhi_epi8(v0, zero), weights);
            let y0 = _mm_srli_epi32(_mm_add_epi32(_mm_hadd_epi32(lo0, hi0), c128), 8);

            let lo1 = _mm_madd_epi16(_mm_unpacklo_epi8(v1, zero), weights);
            let hi1 = _mm_madd_epi16(_mm_unpackhi_epi8(v1, zero), weights);
            let y1 = _mm_srli_epi32(_mm_add_epi32(_mm_hadd_epi32(lo1, hi1), c128), 8);

            let p16 = _mm_packs_epi32(y0, y1);
            let p8 = _mm_packus_epi16(p16, zero);
            _mm_storel_epi64(dst_ptr.add(k * 8).cast::<__m128i>(), p8);
        }
    }
    luma_slice_scalar(&mut dst[blocks * 8..], &src[blocks * 32..]);
}

/// The pixels under `region`, opaque, in normal colours and 8 bits per channel (HDR monitors
/// were converted when frozen). Waits for the graphics card; [`start_read`] does not.
///
/// The bitmap has the size of the region's bounds. Pixels outside every monitor (gaps between
/// monitors) are transparent. For [`Region::Path`] the pixels outside the shape are
/// transparent too.
pub fn read_region(frozen: &Frozen, region: &Region) -> Result<Bitmap, CaptureError> {
    let mut readback = start_read(frozen, region)?;
    Ok(readback.wait()?.bitmap)
}

/// True when every pixel is black (alpha is not looked at), as protected content and a
/// screen that is off come out. True for an empty bitmap.
pub fn is_all_black(b: &Bitmap) -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: runtime-checked AVX2 support above.
            return unsafe { is_all_black_avx2(&b.bgra) };
        }
        if std::arch::is_x86_feature_detected!("sse2") {
            // SAFETY: runtime-checked SSE2 support above.
            return unsafe { is_all_black_sse2(&b.bgra) };
        }
    }
    is_all_black_scalar(&b.bgra)
}

#[inline]
fn is_all_black_scalar(bgra: &[u8]) -> bool {
    const RGB_MASK: u32 = 0x00ff_ffff;
    bgra.as_chunks::<4>()
        .0
        .iter()
        .all(|p| u32::from_le_bytes(*p) & RGB_MASK == 0)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn is_all_black_avx2(bgra: &[u8]) -> bool {
    use std::arch::x86_64::{
        __m256i, _mm256_loadu_si256, _mm256_or_si256, _mm256_set1_epi32, _mm256_testz_si256,
    };

    let rgb_mask = _mm256_set1_epi32(0x00ff_ffff);
    let ptr = bgra.as_ptr();
    let chunks = bgra.len() / 64;
    for k in 0..chunks {
        // SAFETY: `k < chunks` ensures `k * 64 + 64 <= bgra.len()`.
        let all_zero = unsafe {
            let v0 = _mm256_loadu_si256(ptr.add(k * 64).cast::<__m256i>());
            let v1 = _mm256_loadu_si256(ptr.add(k * 64 + 32).cast::<__m256i>());
            _mm256_testz_si256(_mm256_or_si256(v0, v1), rgb_mask) != 0
        };
        if !all_zero {
            return false;
        }
    }
    is_all_black_scalar(&bgra[chunks * 64..])
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
unsafe fn is_all_black_sse2(bgra: &[u8]) -> bool {
    use std::arch::x86_64::{
        __m128i, _mm_and_si128, _mm_cmpeq_epi32, _mm_loadu_si128, _mm_movemask_epi8, _mm_or_si128,
        _mm_set1_epi32, _mm_setzero_si128,
    };

    let rgb_mask = _mm_set1_epi32(0x00ff_ffff);
    let zero = _mm_setzero_si128();
    let ptr = bgra.as_ptr();
    let chunks = bgra.len() / 32;
    for k in 0..chunks {
        // SAFETY: `k < chunks` ensures `k * 32 + 32 <= bgra.len()`.
        let all_zero = unsafe {
            let v0 = _mm_loadu_si128(ptr.add(k * 32).cast::<__m128i>());
            let v1 = _mm_loadu_si128(ptr.add(k * 32 + 16).cast::<__m128i>());
            let rgb = _mm_and_si128(_mm_or_si128(v0, v1), rgb_mask);
            _mm_movemask_epi8(_mm_cmpeq_epi32(rgb, zero)) == 0xffff
        };
        if !all_zero {
            return false;
        }
    }
    is_all_black_scalar(&bgra[chunks * 32..])
}

/// Copies `src` (a slice of 4-byte BGRA pixels) into uninitialised `dst` (same length),
/// forcing alpha to `0xFF` and, with `CHECK`, returning the OR of all source pixels.
#[inline]
fn copy_opaque_row<const CHECK: bool>(dst: &mut [MaybeUninit<u8>], src: &[u8]) -> u32 {
    assert_eq!(dst.len(), src.len());
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: runtime-checked AVX2 support and `dst.len() == src.len()` above.
            return unsafe { copy_opaque_row_avx2::<CHECK>(dst, src) };
        }
    }
    copy_opaque_row_scalar::<CHECK>(dst, src)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn copy_opaque_row_avx2<const CHECK: bool>(dst: &mut [MaybeUninit<u8>], src: &[u8]) -> u32 {
    use std::arch::x86_64::{
        __m256i, _mm_cvtsi128_si32, _mm_or_si128, _mm_shuffle_epi32, _mm256_castsi256_si128,
        _mm256_extracti128_si256, _mm256_loadu_si256, _mm256_or_si256, _mm256_set1_epi32,
        _mm256_setzero_si256, _mm256_storeu_si256,
    };

    let n = src.len().min(dst.len());
    let chunks = n / 64;
    let alpha = _mm256_set1_epi32(0xff00_0000u32 as i32);
    let mut acc0 = _mm256_setzero_si256();
    let mut acc1 = _mm256_setzero_si256();
    let src_ptr = src.as_ptr();
    let dst_ptr = dst.as_mut_ptr().cast::<u8>();

    for k in 0..chunks {
        // SAFETY: `k < chunks` guarantees `k * 64 + 64 <= src.len()` and `<= dst.len()`.
        unsafe {
            let v0 = _mm256_loadu_si256(src_ptr.add(k * 64).cast::<__m256i>());
            let v1 = _mm256_loadu_si256(src_ptr.add(k * 64 + 32).cast::<__m256i>());
            if CHECK {
                acc0 = _mm256_or_si256(acc0, v0);
                acc1 = _mm256_or_si256(acc1, v1);
            }
            _mm256_storeu_si256(
                dst_ptr.add(k * 64).cast::<__m256i>(),
                _mm256_or_si256(v0, alpha),
            );
            _mm256_storeu_si256(
                dst_ptr.add(k * 64 + 32).cast::<__m256i>(),
                _mm256_or_si256(v1, alpha),
            );
        }
    }

    let mut colour = if CHECK {
        let combined = _mm256_or_si256(acc0, acc1);
        let hi = _mm256_extracti128_si256(combined, 1);
        let lo = _mm256_castsi256_si128(combined);
        let x128 = _mm_or_si128(lo, hi);
        let x64 = _mm_or_si128(x128, _mm_shuffle_epi32(x128, 0x4E));
        let x32 = _mm_or_si128(x64, _mm_shuffle_epi32(x64, 0xB1));
        _mm_cvtsi128_si32(x32) as u32
    } else {
        0
    };
    let tail = chunks * 64;
    if tail < n {
        colour |= copy_opaque_row_scalar::<CHECK>(&mut dst[tail..n], &src[tail..n]);
    }
    colour
}

#[inline]
fn copy_opaque_row_scalar<const CHECK: bool>(dst: &mut [MaybeUninit<u8>], src: &[u8]) -> u32 {
    const ALPHA: u32 = 0xff00_0000;
    let pixels = src.len().min(dst.len()) / 4;
    let mut c0 = 0u32;
    let mut c1 = 0u32;
    let mut c2 = 0u32;
    let mut c3 = 0u32;
    let chunks = pixels / 4;
    let mut src_ptr = src.as_ptr();
    let mut dst_ptr = dst.as_mut_ptr();
    for _ in 0..chunks {
        // SAFETY: `chunks * 16 <= pixels * 4 <= src.len().min(dst.len())`, so all 4 unaligned
        // 32-bit reads and writes stay strictly within `src` and `dst`.
        unsafe {
            let v0 = src_ptr.cast::<u32>().read_unaligned();
            let v1 = src_ptr.add(4).cast::<u32>().read_unaligned();
            let v2 = src_ptr.add(8).cast::<u32>().read_unaligned();
            let v3 = src_ptr.add(12).cast::<u32>().read_unaligned();
            if CHECK {
                c0 |= v0;
                c1 |= v1;
                c2 |= v2;
                c3 |= v3;
            }
            dst_ptr.cast::<u32>().write_unaligned(v0 | ALPHA);
            dst_ptr.add(4).cast::<u32>().write_unaligned(v1 | ALPHA);
            dst_ptr.add(8).cast::<u32>().write_unaligned(v2 | ALPHA);
            dst_ptr.add(12).cast::<u32>().write_unaligned(v3 | ALPHA);
            src_ptr = src_ptr.add(16);
            dst_ptr = dst_ptr.add(16);
        }
    }
    let mut colour = c0 | c1 | c2 | c3;
    for _ in (chunks * 4)..pixels {
        // SAFETY: remaining pixels stay strictly within `pixels * 4 <= src.len().min(dst.len())`.
        unsafe {
            let v = src_ptr.cast::<u32>().read_unaligned();
            if CHECK {
                colour |= v;
            }
            dst_ptr.cast::<u32>().write_unaligned(v | ALPHA);
            src_ptr = src_ptr.add(4);
            dst_ptr = dst_ptr.add(4);
        }
    }
    colour
}

/// Copies a single full-bounds monitor readback directly into an unzeroed `Vec` in one pass
/// (copy + opaque alpha OR + non-black check), avoiding upfront 33 MB zero-faulting and
/// redundant readback memory traffic. `None` once `stop` says so (looked at every [`BAND`]
/// rows).
fn paste_direct(
    bounds: Rect,
    pixels: &[u8],
    pitch: usize,
    stop: &dyn Fn() -> bool,
) -> Option<(Bitmap, bool)> {
    let size = bounds.size();
    let w = size.w as usize;
    let h = size.h as usize;
    let row = w * 4;
    let total = row.saturating_mul(h);
    let mut bgra: Vec<u8> = Vec::with_capacity(total);
    const ALPHA: u32 = 0xff00_0000;
    let mut colour = 0u32;
    let mut written = 0usize;
    let mut stopped = false;
    if row > 0 && pitch >= row {
        let spare = bgra.spare_capacity_mut();
        let contiguous = pitch == row && pixels.len() >= total && spare.len() >= total;
        let mut y = 0;
        'bands: while y < h {
            if stop() {
                stopped = true;
                break;
            }
            let band = BAND.min(h - y);
            if contiguous {
                let (from, to) = (y * row, (y + band) * row);
                colour |= copy_opaque_row::<true>(&mut spare[from..to], &pixels[from..to]);
                written = to;
            } else {
                for i in y..y + band {
                    let Some(src) = pixels.get(i * pitch..i * pitch + row) else {
                        break 'bands;
                    };
                    let Some(dst) = spare.get_mut(written..written + row) else {
                        break 'bands;
                    };
                    colour |= copy_opaque_row::<true>(dst, src);
                    written += row;
                }
            }
            y += band;
        }
        // SAFETY: `written` bytes in `bgra`'s spare capacity (starting at 0, bounded by
        // `total <= bgra.capacity()`) were just initialised above.
        unsafe { bgra.set_len(written) };
    }
    if stopped {
        return None;
    }
    if bgra.len() < total {
        bgra.resize(total, 0);
    }
    Some((Bitmap { size, bgra }, colour & !ALPHA != 0))
}

/// Copies `pixels`, BGRA rows covering `part` and `pitch` bytes apart, into `out`, which
/// covers `bounds`, and makes them opaque: the only copy of the pixels on the way. `part`
/// lies inside `bounds`. True when a copied pixel is not black; `None` once `stop` says so
/// (looked at every [`BAND`] rows).
fn paste(
    out: &mut Bitmap,
    bounds: Rect,
    part: Rect,
    pixels: &[u8],
    pitch: usize,
    stop: &dyn Fn() -> bool,
) -> Option<bool> {
    let row = part.width() as usize * 4;
    let stride = out.size.w as usize * 4;
    let (Ok(x), Ok(y0)) = (
        usize::try_from(part.left - bounds.left),
        usize::try_from(part.top - bounds.top),
    ) else {
        return Some(false);
    };
    if row == 0 || pitch < row {
        return Some(false);
    }
    // Whole pixels as 32-bit words (BGRA, little-endian: alpha is the top byte), which the
    // compiler turns into wide loads and stores.
    const ALPHA: u32 = 0xff00_0000;
    let mut colour = 0u32;
    let opaque = |dst: &mut [u8], src: &[u8], colour: &mut u32| {
        for (d, s) in dst
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(src.as_chunks::<4>().0)
        {
            let px = u32::from_le_bytes(*s);
            *colour |= px;
            *d = (px | ALPHA).to_le_bytes();
        }
    };
    if part == bounds && pitch == row && pixels.len() >= out.bgra.len() {
        let len = out.bgra.len();
        for (dst, src) in out
            .bgra
            .chunks_mut(BAND * row)
            .zip(pixels[..len].chunks(BAND * row))
        {
            if stop() {
                return None;
            }
            opaque(dst, src, &mut colour);
        }
        return Some(colour & !ALPHA != 0);
    }
    for i in 0..part.height() as usize {
        if i % BAND == 0 && stop() {
            return None;
        }
        let start = (y0 + i) * stride + x * 4;
        let (Some(src), Some(dst)) = (
            pixels.get(i * pitch..i * pitch + row),
            out.bgra.get_mut(start..start + row),
        ) else {
            break;
        };
        opaque(dst, src, &mut colour);
    }
    Some(colour & !ALPHA != 0)
}

/// Clears every pixel of `b` (the picture of `path`'s bounds) outside `path`: what clearing
/// the pixels where [`ClosedPath::mask`] has alpha 0 gives, without making that mask (a
/// second buffer the picture's size). Returns true when at least one kept pixel is not black.
///
/// The runs outside the shape are zeroed whole and never read; the pixels inside are read
/// only until the first one that is not black.
fn keep_inside(b: &mut Bitmap, path: &ClosedPath) -> bool {
    const RGB_MASK: u32 = 0x00ff_ffff;
    let bounds = path.bounds();
    let width = bounds.width() as usize;
    let whole = width
        .saturating_mul(bounds.height() as usize)
        .saturating_mul(4);
    // As the mask had them: the pixels both hold, in the order of the bytes.
    let len = b.bgra.len().min(whole) / 4 * 4;
    let bgra = &mut b.bgra[..len];
    let mut lit = false;
    // Everything before `done` is as it ends: the runs come in the order of the bytes.
    let mut done = 0;
    path.for_each_span(|row, from, to| {
        let start = ((row * width + from) * 4).min(len);
        let end = ((row * width + to) * 4).min(len);
        if let Some(outside) = bgra.get_mut(done..start) {
            outside.fill(0);
        }
        if !lit && let Some(inside) = bgra.get(start..end) {
            lit = inside
                .as_chunks::<4>()
                .0
                .iter()
                .any(|px| u32::from_le_bytes(*px) & RGB_MASK != 0);
        }
        done = done.max(end);
    });
    if let Some(outside) = bgra.get_mut(done..len) {
        outside.fill(0);
    }
    lit
}

/// Clears every pixel outside `path` in `rows`, the picture of its bounds with the rows
/// bottom-up (a DIB's order, as a [`Tap`] has them): what [`keep_inside`] clears in the
/// picture. The runs outside the shape are zeroed whole; the pixels inside are not touched.
fn clear_outside_bottom_up(path: &ClosedPath, rows: &mut [u8]) {
    let bounds = path.bounds();
    let (w, h) = (bounds.width() as usize, bounds.height() as usize);
    // Pixels `from..to` of row `row`, counted from the top of the picture.
    let mut clear = |row: usize, from: usize, to: usize| {
        let at = (h - 1 - row) * w * 4;
        if let Some(outside) = rows.get_mut(at + from * 4..at + to * 4) {
            outside.fill(0);
        }
    };
    // The rows above `row` are done, and `row` up to pixel `x`: the runs come top to
    // bottom, and left to right in a row.
    let (mut row, mut x) = (0, 0);
    path.for_each_span(|r, from, to| {
        while row < r.min(h) {
            clear(row, x, w);
            (row, x) = (row + 1, 0);
        }
        if row < h {
            clear(row, x, from);
            x = to;
        }
    });
    while row < h {
        clear(row, x, w);
        (row, x) = (row + 1, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use snip_geometry::{FreeformPath, Point};

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    /// Rows for `r`, `pad` bytes apart past each row's pixels (a mapped texture's pitch),
    /// each pixel holding its own desktop x and y, alpha 0 as a desktop frame may have it.
    fn frame(r: Rect, pad: usize) -> (Vec<u8>, usize) {
        let mut v = Vec::new();
        for y in r.top..r.bottom {
            for x in r.left..r.right {
                v.extend_from_slice(&[x as u8, y as u8, 7, 0]);
            }
            v.extend(std::iter::repeat_n(0xAB, pad));
        }
        (v, r.width() as usize * 4 + pad)
    }

    #[test]
    fn parts_land_in_place_and_gaps_stay_transparent() {
        // Two monitors' parts of a selection 0,0..6,3: columns 0..2 and 4..6, a gap between.
        let bounds = rect(10, 20, 16, 23);
        let mut out = Bitmap::new(bounds.size());
        for (part, pad) in [(rect(10, 20, 12, 23), 0), (rect(14, 20, 16, 23), 24)] {
            let (pixels, pitch) = frame(part, pad);
            assert_eq!(
                paste(&mut out, bounds, part, &pixels, pitch, &never),
                Some(true)
            );
        }
        assert_eq!(out.pixel(0, 0), Some([10, 20, 7, 255]));
        assert_eq!(out.pixel(5, 2), Some([15, 22, 7, 255]));
        assert_eq!(out.pixel(2, 1), Some([0, 0, 0, 0]), "gap");
    }

    #[test]
    fn gap_check_matches_pixel_coverage_for_two_monitors() {
        let bounds = rect(-2, -1, 2, 2);
        let mut pieces = Vec::new();
        for x in bounds.left..bounds.right {
            for y in bounds.top..bounds.bottom {
                for right in x + 1..=bounds.right {
                    for bottom in y + 1..=bounds.bottom {
                        pieces.push(rect(x, y, right, bottom));
                    }
                }
            }
        }
        for &a in &pieces {
            for &b in &pieces {
                let gap = (bounds.top..bounds.bottom).any(|y| {
                    (bounds.left..bounds.right).any(|x| {
                        let p = Point { x, y };
                        !a.contains(p) && !b.contains(p)
                    })
                });
                let clear = leaves_gaps(bounds, &[(a, &[], 0), (b, &[], 0)]);
                // Overlap can conservatively clear even if all pixels are covered.
                if gap || a.intersect(&b).is_none() {
                    assert_eq!(clear, gap, "{a:?} {b:?}");
                }
            }
        }
    }

    #[test]
    fn overlapping_parts_count_as_gaps() {
        // Two 2x2 parts of a 4x2 selection overlap by a column, so their areas sum to the
        // whole (8 pixels) while column 3 is covered by neither.
        let bounds = rect(0, 0, 4, 2);
        let data = [0u8; 16];
        let overlapping: [Part<'_>; 2] = [
            (rect(0, 0, 2, 2), &data[..], 8),
            (rect(1, 0, 3, 2), &data[..], 8),
        ];
        assert!(leaves_gaps(bounds, &overlapping));
        let whole: [Part<'_>; 1] = [(bounds, &data[..], 16)];
        assert!(!leaves_gaps(bounds, &whole));
    }

    #[test]
    fn split_copy_detects_colour_in_either_band_and_keeps_writing_after_it() {
        let bounds = rect(-3, 0, 5, BAND as i32 + 1);
        let left = Rect { right: 0, ..bounds };
        let right = Rect { left: 0, ..bounds };
        let mut a = vec![0; left.height() as usize * 16];
        let mut b = vec![0; right.height() as usize * 20];
        for p in b.as_chunks_mut::<4>().0 {
            p[3] = 255;
        }
        for n in 0..3 {
            if n == 1 {
                b[BAND * 20 + 18] = 1;
            } else if n == 2 {
                a[0] = 2;
            }
            let parts: [Part<'_>; 2] = [(left, &a, 16), (right, &b, 20)];
            let got = assemble_split(bounds, &Region::Rect(bounds), &parts, None, &never).unwrap();
            let mut expected = Bitmap::new(bounds.size());
            for (part, data, pitch) in parts {
                paste(&mut expected, bounds, part, data, pitch, &never);
            }
            assert_eq!(got.bitmap, expected);
            assert_eq!(got.all_black, n == 0);
        }
    }

    #[test]
    fn a_black_part_is_told_while_copying() {
        let part = rect(0, 0, 3, 2);
        let mut out = Bitmap::new(part.size());
        let black = vec![0u8; 3 * 4 * 2];
        assert_eq!(paste(&mut out, part, part, &black, 12, &never), Some(false));
        assert!(is_all_black(&out));
        assert_eq!(out.pixel(2, 1), Some([0, 0, 0, 255]), "opaque");
    }

    #[test]
    fn outside_the_path_is_transparent() {
        let mut f = FreeformPath::new();
        for (x, y) in [(0, 0), (20, 0), (0, 20)] {
            f.push(Point { x, y });
        }
        let path = f.close().unwrap();
        let b = path.bounds();
        let mut out = Bitmap::new(b.size());
        let (pixels, pitch) = frame(b, 8);
        paste(&mut out, b, b, &pixels, pitch, &never);
        let lit = keep_inside(&mut out, &path);
        assert!(lit);
        assert_eq!(out.pixel(2, 2), Some([2, 2, 7, 255]));
        assert_eq!(out.pixel(19, 19), Some([0, 0, 0, 0]));
        // When only pixels outside the path were non-black, `keep_inside` reports all black.
        let mut only_outside = Bitmap::new(b.size());
        let last = only_outside.bgra.len() - 4;
        only_outside.bgra[last..].copy_from_slice(&[50, 60, 70, 255]);
        assert!(!keep_inside(&mut only_outside, &path));
        assert!(is_all_black(&only_outside));
    }

    /// A tap that keeps its block and hands it over when told.
    struct Block {
        rows: Vec<u8>,
        out: std::sync::mpsc::Sender<(Vec<u8>, bool)>,
    }

    impl Tap for Block {
        fn rows(&mut self, size: Size) -> Option<&mut [u8]> {
            self.rows = vec![0xEE; size.w as usize * size.h as usize * 4];
            Some(&mut self.rows)
        }

        fn done(self: Box<Self>, written: bool) {
            let _ = self.out.send((self.rows, written));
        }
    }

    #[test]
    fn a_freeform_s_tap_gets_the_cut_picture_bottom_up() {
        // A star that crosses itself, over more than one band of rows: rows without any
        // pixel inside, rows with two runs, the middle left out.
        let mut f = FreeformPath::new();
        for (x, y) in [(50, 0), (79, 190), (2, 75), (98, 75), (21, 190)] {
            f.push(Point { x, y });
        }
        let path = f.close().unwrap();
        let b = path.bounds();
        assert!(b.height() as usize > 2 * BAND);
        let (pixels, pitch) = frame(b, 8);
        let parts: [Part<'_>; 1] = [(b, &pixels, pitch)];
        let (out, taken) = std::sync::mpsc::channel();
        let tap = Box::new(Block {
            rows: Vec::new(),
            out,
        });
        let region = Region::Path(path.clone());
        let got = assemble_split(b, &region, &parts, Some(tap), &never).unwrap();
        let (rows, written) = taken.recv().unwrap();
        assert!(written);
        // The picture, cut to the shape, with its rows the other way up.
        let row = b.width() as usize * 4;
        let expected: Vec<u8> = got
            .bitmap
            .bgra
            .chunks_exact(row)
            .rev()
            .flatten()
            .copied()
            .collect();
        assert!(rows == expected);
        assert_eq!(got.bitmap.pixel(48, 20), Some([50, 20, 7, 255]), "inside");
        assert_eq!(got.bitmap.pixel(48, 100), Some([0, 0, 0, 0]), "the middle");
        assert_eq!(got.bitmap.pixel(0, 0), Some([0, 0, 0, 0]), "outside");

        // A shape that is not the picture's: the tap is told nothing was written.
        let other = rect(b.left, b.top, b.right + 3, b.bottom);
        let (pixels, pitch) = frame(other, 0);
        let parts: [Part<'_>; 1] = [(other, &pixels, pitch)];
        let (out, taken) = std::sync::mpsc::channel();
        let tap = Box::new(Block {
            rows: Vec::new(),
            out,
        });
        assert!(assemble_split(other, &region, &parts, Some(tap), &never).is_some());
        assert!(!taken.recv().unwrap().1);
    }

    /// What `keep_inside` did before it walked the path's runs: the mask, pixel by pixel.
    fn keep_inside_by_mask(b: &mut Bitmap, mask: &Bitmap) -> bool {
        let mut colour = 0u32;
        for (px, m) in b
            .bgra
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(mask.bgra.as_chunks::<4>().0)
        {
            if m[3] == 0 {
                *px = [0; 4];
            } else {
                colour |= u32::from_le_bytes(*px);
            }
        }
        colour & 0x00ff_ffff != 0
    }

    #[test]
    fn keeping_inside_by_runs_gives_the_masks_pixels() {
        // A triangle, a star that crosses itself (its middle is outside), a shape with a
        // notch and flat edges, and one drawn at negative coordinates.
        let shapes: [&[(i32, i32)]; 4] = [
            &[(0, 0), (20, 0), (0, 20)],
            &[(50, 0), (79, 90), (2, 35), (98, 35), (21, 90)],
            &[
                (0, 0),
                (30, 0),
                (30, 9),
                (12, 9),
                (12, 17),
                (30, 17),
                (30, 26),
                (0, 26),
            ],
            &[(-40, -7), (-3, -30), (11, 4), (-20, -12), (-33, 9)],
        ];
        for points in shapes {
            let mut f = FreeformPath::new();
            for &(x, y) in points {
                f.push(Point { x, y });
            }
            let path = f.close().unwrap();
            let mask = path.mask();
            let size = path.bounds().size();
            let len = size.w as usize * size.h as usize * 4;
            // Every pixel coloured; only the first inside one; only the last inside one;
            // colour outside the shape only; alpha alone inside.
            let inside: Vec<usize> = (0..len / 4).filter(|i| mask.bgra[i * 4 + 3] != 0).collect();
            let outside = (0..len / 4).find(|i| mask.bgra[i * 4 + 3] == 0).unwrap();
            let (first, last) = (inside[0], inside[inside.len() - 1]);
            let mut pictures = vec![Bitmap {
                size,
                bgra: (0..len).map(|i| (i * 7 + 1) as u8 | 1).collect(),
            }];
            for (at, px) in [
                (first, [0, 0, 9, 255]),
                (last, [3, 0, 0, 255]),
                (outside, [50, 60, 70, 255]),
                (first, [0, 0, 0, 255]),
            ] {
                let mut b = Bitmap::new(size);
                b.bgra[at * 4..at * 4 + 4].copy_from_slice(&px);
                pictures.push(b);
            }
            for (n, picture) in pictures.into_iter().enumerate() {
                let (mut by_runs, mut by_mask) = (picture.clone(), picture);
                let lit = keep_inside(&mut by_runs, &path);
                assert_eq!(
                    lit,
                    keep_inside_by_mask(&mut by_mask, &mask),
                    "{points:?} #{n}"
                );
                assert_eq!(lit, n < 3, "{points:?} #{n}");
                assert_eq!(by_runs, by_mask, "{points:?} #{n}");
            }
        }
    }

    #[test]
    fn all_black_ignores_alpha() {
        let mut b = Bitmap::new(Size { w: 2, h: 1 });
        assert!(is_all_black(&b));
        b.bgra[3] = 255;
        assert!(is_all_black(&b));
        b.bgra[5] = 1;
        assert!(!is_all_black(&b));
    }

    #[test]
    fn luma_paste_matches_snip_geometry_luma_bgra() {
        let bounds = rect(10, 20, 16, 23);
        let size = bounds.size();
        let mut out = vec![0u8; (size.w * size.h) as usize];
        for (part, pad) in [(rect(10, 20, 13, 23), 0), (rect(13, 20, 16, 23), 12)] {
            let (pixels, pitch) = frame(part, pad);
            paste_luma(&mut out, size, bounds, part, &pixels, pitch, &never);
        }
        let grid = LumaGrid { size, luma: out };
        for y in 0..size.h as i32 {
            for x in 0..size.w as i32 {
                let expected = luma_bgra([(10 + x) as u8, (20 + y) as u8, 7, 0]);
                assert_eq!(grid.sample(x, y), Some(expected));
            }
        }
        assert_eq!(grid.sample(-1, 0), None);
        assert_eq!(grid.sample(size.w as i32, 0), None);
    }

    #[test]
    fn paste_direct_handles_contiguous_padded_and_odd_widths() {
        for (w, h, pad) in [(1, 1, 0), (3, 2, 0), (5, 3, 12), (8, 4, 0), (11, 5, 20)] {
            let bounds = rect(10, 20, 10 + w, 20 + h);
            let (pixels, pitch) = frame(bounds, pad);
            let (direct, lit_direct) = paste_direct(bounds, &pixels, pitch, &never).unwrap();
            let mut ref_out = Bitmap::new(bounds.size());
            let lit_ref = paste(&mut ref_out, bounds, bounds, &pixels, pitch, &never).unwrap();
            assert_eq!(direct, ref_out, "mismatch for {w}x{h} pad={pad}");
            assert_eq!(lit_direct, lit_ref, "lit mismatch for {w}x{h} pad={pad}");
            assert!(lit_direct);
        }
        // All-black frame with zero alpha must become opaque black with `lit == false`.
        let bounds = rect(0, 0, 7, 3);
        let pitch = 7 * 4 + 8;
        let zeros = vec![0u8; pitch * 3];
        let (black, lit) = paste_direct(bounds, &zeros, pitch, &never).unwrap();
        assert!(!lit);
        assert!(is_all_black(&black));
        assert!(black.bgra.as_chunks::<4>().0.iter().all(|px| px[3] == 255));
    }

    #[test]
    fn simd_luma_matches_luma_bgra_across_patterns_and_tails() {
        for len in [0usize, 1, 3, 7, 8, 9, 15, 16, 17, 31, 32, 33, 257] {
            let mut seed = 0x517C_C1B7u32 ^ (len as u32);
            let mut src = vec![0u8; len * 4];
            for px in src.as_chunks_mut::<4>().0 {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                *px = [
                    (seed >> 1) as u8,
                    (seed >> 9) as u8,
                    (seed >> 17) as u8,
                    (seed >> 25) as u8,
                ];
            }
            let expected: Vec<u8> = src
                .as_chunks::<4>()
                .0
                .iter()
                .map(|&p| luma_bgra(p))
                .collect();
            let mut got = vec![0xAAu8; len];
            luma_slice(&mut got, &src);
            assert_eq!(got, expected, "dispatch len={len}");

            #[cfg(target_arch = "x86_64")]
            {
                if std::arch::is_x86_feature_detected!("ssse3") {
                    got.fill(0xAA);
                    // SAFETY: runtime-checked SSSE3 support above.
                    unsafe { luma_slice_ssse3(&mut got, &src) };
                    assert_eq!(got, expected, "ssse3 len={len}");
                }
                if std::arch::is_x86_feature_detected!("avx2") {
                    got.fill(0xAA);
                    // SAFETY: runtime-checked AVX2 support above.
                    unsafe { luma_slice_avx2(&mut got, &src) };
                    assert_eq!(got, expected, "avx2 len={len}");
                }
            }
        }
    }

    #[test]
    fn simd_is_all_black_matches_scalar_across_positions_and_tails() {
        for len in [0usize, 1, 3, 7, 8, 9, 15, 16, 17, 31, 32, 33, 65] {
            // All-black with varied non-zero alpha bytes.
            let mut bgra = vec![0u8; len * 4];
            for (i, px) in bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                px[3] = ((i * 37) & 0xff) as u8;
            }
            assert!(is_all_black_scalar(&bgra), "scalar black len={len}");
            #[cfg(target_arch = "x86_64")]
            {
                if std::arch::is_x86_feature_detected!("sse2") {
                    // SAFETY: runtime-checked SSE2 support above.
                    assert!(unsafe { is_all_black_sse2(&bgra) }, "sse2 black len={len}");
                }
                if std::arch::is_x86_feature_detected!("avx2") {
                    // SAFETY: runtime-checked AVX2 support above.
                    assert!(unsafe { is_all_black_avx2(&bgra) }, "avx2 black len={len}");
                }
            }
            // Single non-zero channel at first, middle, and last pixel.
            let positions: Vec<usize> = if len == 0 {
                Vec::new()
            } else {
                vec![0, len / 2, len - 1]
            };
            for pos in positions {
                for ch in 0..3 {
                    bgra[pos * 4 + ch] = 1;
                    assert!(!is_all_black_scalar(&bgra));
                    #[cfg(target_arch = "x86_64")]
                    {
                        if std::arch::is_x86_feature_detected!("sse2") {
                            // SAFETY: runtime-checked SSE2 support above.
                            let black = unsafe { is_all_black_sse2(&bgra) };
                            assert!(!black, "sse2 lit len={len} pos={pos} ch={ch}");
                        }
                        if std::arch::is_x86_feature_detected!("avx2") {
                            // SAFETY: runtime-checked AVX2 support above.
                            let black = unsafe { is_all_black_avx2(&bgra) };
                            assert!(!black, "avx2 lit len={len} pos={pos} ch={ch}");
                        }
                    }
                    bgra[pos * 4 + ch] = 0;
                }
            }
        }
    }

    #[test]
    fn simd_copy_opaque_row_matches_scalar_across_lengths_and_check_modes() {
        for len in [0usize, 1, 3, 4, 7, 8, 15, 16, 17, 31, 32, 33, 65] {
            let mut seed = 0xDEAD_BEEFu32 ^ (len as u32);
            let mut src = vec![0u8; len * 4];
            for px in src.as_chunks_mut::<4>().0 {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                *px = [
                    (seed >> 1) as u8,
                    (seed >> 9) as u8,
                    (seed >> 17) as u8,
                    (seed >> 25) as u8,
                ];
            }
            let run = |f: fn(&mut [MaybeUninit<u8>], &[u8]) -> u32| -> (Vec<u8>, u32) {
                let mut out = vec![MaybeUninit::new(0x55u8); src.len()];
                let or = f(&mut out, &src);
                // SAFETY: `f` initialized all `src.len()` bytes.
                let bytes = out
                    .into_iter()
                    .map(|m| unsafe { m.assume_init() })
                    .collect();
                (bytes, or)
            };
            let (exp_c, exp_or) = run(copy_opaque_row_scalar::<true>);
            let (exp_n, exp_zero) = run(copy_opaque_row_scalar::<false>);
            assert_eq!(exp_c, exp_n);
            assert_eq!(exp_zero, 0);

            assert_eq!(run(copy_opaque_row::<true>), (exp_c.clone(), exp_or));
            assert_eq!(run(copy_opaque_row::<false>), (exp_n.clone(), 0));

            #[cfg(target_arch = "x86_64")]
            if std::arch::is_x86_feature_detected!("avx2") {
                let mut out_c = vec![MaybeUninit::new(0x55u8); src.len()];
                // SAFETY: runtime-checked AVX2 support above.
                let or_c = unsafe { copy_opaque_row_avx2::<true>(&mut out_c, &src) };
                // SAFETY: `copy_opaque_row_avx2` initialized all bytes.
                let got_c: Vec<u8> = out_c
                    .into_iter()
                    .map(|m| unsafe { m.assume_init() })
                    .collect();
                assert_eq!((got_c, or_c), (exp_c, exp_or), "avx2 CHECK=true len={len}");

                let mut out_n = vec![MaybeUninit::new(0x55u8); src.len()];
                // SAFETY: runtime-checked AVX2 support above.
                let or_n = unsafe { copy_opaque_row_avx2::<false>(&mut out_n, &src) };
                // SAFETY: `copy_opaque_row_avx2` initialized all bytes.
                let got_n: Vec<u8> = out_n
                    .into_iter()
                    .map(|m| unsafe { m.assume_init() })
                    .collect();
                assert_eq!((got_n, or_n), (exp_n, 0), "avx2 CHECK=false len={len}");
            }
        }
    }
}
