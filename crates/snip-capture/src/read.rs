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
pub(crate) const OFF_THREAD_MIN: usize = 1 << 20;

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

/// Follows a tap from the readback into the queued copy. Cancellation can
/// drop either one before the first row is requested.
#[derive(Default)]
struct PendingTap(Option<Box<dyn Tap>>);

impl PendingTap {
    fn take(&mut self) -> Option<Box<dyn Tap>> {
        self.0.take()
    }
}

impl Drop for PendingTap {
    fn drop(&mut self) {
        if let Some(tap) = self.take() {
            // A cancellation callback cannot unwind through another destructor.
            let _ = snip_win::catch_panic(std::panic::AssertUnwindSafe(|| tap.done(false)));
        }
    }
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
    tap: PendingTap,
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
    read(frozen, region, false)
}

/// As [`start_read`], excluding a screenshot's optional pointer. For scanning text,
/// QR codes and sampling colours, including when the pointer is visible on the overlay.
pub fn start_read_without_pointer(
    frozen: &Frozen,
    region: &Region,
) -> Result<Readback, CaptureError> {
    read(frozen, region, true)
}

fn read(frozen: &Frozen, region: &Region, clean: bool) -> Result<Readback, CaptureError> {
    let bounds = region.bounds();
    let parts = frozen.stage_parts(bounds, clean)?;
    Ok(Readback {
        bounds,
        region: region.clone(),
        parts,
        mapped: Vec::new(),
        copy: None,
        tap: PendingTap::default(),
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
        if self.copying() {
            tap.done(false);
        } else {
            self.tap = PendingTap(Some(tap));
        }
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
        if let Some(result) = CopyJob::take_from(&mut self.copy, wait) {
            let got = match result {
                Taken::Running => return Ok(None),
                Taken::Done(data) => data,
                Taken::Lost => None,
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
            let (bitmap, lit) = paste_direct(bounds, data, pitch);
            self.out = Some(bitmap);
            lit
        } else {
            let dst = self.out.get_or_insert_with(|| Bitmap::new(bounds.size()));
            paste(dst, bounds, part, data, pitch)
        };
        self.lit |= lit;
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
        let (bounds, region, tap) = (
            self.bounds,
            self.region.clone(),
            std::mem::take(&mut self.tap),
        );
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
    mut tap: PendingTap,
    stop: &(dyn Fn() -> bool + Sync),
) -> Option<Picture> {
    let size = bounds.size();
    let (w, h) = (size.w as usize, size.h as usize);
    let row = w * 4;
    let total = row.checked_mul(h)?;
    let gaps = leaves_gaps(bounds, parts);
    let tap_rows = tap
        .0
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
    if let Some(tap) = tap.into_inner().ok().and_then(|mut tap| tap.take()) {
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

/// One band from a packed mapping. The bottom-up block still needs the rows
/// in reverse order. The regular bitmap can copy the rest of the band in
/// one go once a non-black row has settled the check.
fn copy_packed_band(dst: &mut [MaybeUninit<u8>], src: &[u8], row: usize, bottom_up: bool) -> bool {
    if bottom_up {
        for (to, from) in dst.chunks_exact_mut(row).zip(src.rchunks_exact(row)) {
            copy_opaque_row::<false>(to, from);
        }
        return false;
    }
    for (i, from) in src.chunks_exact(row).enumerate() {
        let end = (i + 1) * row;
        if copy_opaque_row::<true>(&mut dst[i * row..end], from) & 0x00ff_ffff != 0 {
            if end < src.len() {
                copy_opaque_row::<false>(&mut dst[end..], &src[end..]);
            }
            return true;
        }
    }
    false
}

/// Writes rows `ys` of the picture of `bounds` (counted from its top) from `parts` into
/// `out`, which holds the whole picture, opaque as [`paste`] makes them; `bottom_up` as a
/// DIB has them. With `gaps`, what no part covers is written as zero. Rows are written in
/// the order they lie in `out`, which faults fresh pages in fastest. For the picture
/// (top-down), returns whether any copied pixel was non-black.
///
/// # Safety
/// `out` holds `4 * w * h` writable bytes. The rows `ys` are within `0..h`
/// and no one else reads or writes those rows meanwhile.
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
    if let &[(part, data, pitch)] = parts
        && part == bounds
        && row != 0
        && pitch == row
        && let Some(src) = data.get(ys.start * row..ys.end * row)
    {
        let at = if bottom_up { h - ys.end } else { ys.start } * row;
        // SAFETY: this task owns all the contiguous rows in this band, in either
        // order. Both ranges cover exactly ys.len() * row bytes in the image.
        let dst = unsafe { std::slice::from_raw_parts_mut(out.0.add(at).cast(), src.len()) };
        return copy_packed_band(dst, src, row, bottom_up);
    }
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
    wake: Option<Wake>,
}

/// Starts copying `bounds` from `frozen` into staging textures for 1-byte/px luma
/// extraction without waiting for the GPU or faulting `reuse` up front. Pixels between
/// monitors are zero, even when reusing a grid from another layout.
pub fn start_luma_read(
    frozen: &Frozen,
    bounds: Rect,
    mut reuse: Vec<u8>,
) -> Result<LumaReadback, CaptureError> {
    let parts = frozen.stage_parts(bounds, true)?;
    if !reuse.is_empty() && !parts.is_empty() {
        // Layout excludes overlap. Where the parts leave gaps, keep the allocation
        // but let the first resize zero it on the thread that writes the grid.
        let area = |r: Rect| u64::from(r.width()) * u64::from(r.height());
        if parts.iter().map(|(r, _)| area(*r)).sum::<u64>() != area(bounds) {
            reuse.clear();
        }
    }
    Ok(LumaReadback {
        bounds,
        parts,
        mapped: Vec::new(),
        copy: None,
        out: reuse,
        initialized: false,
        wake: None,
    })
}

impl LumaReadback {
    /// Notify the consumer once a background conversion has published its result.
    /// GPU readiness still needs polling until the conversion starts.
    pub fn wake_with(&mut self, wake: Wake) {
        self.wake = Some(wake);
    }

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
        if let Some(result) = CopyJob::take_from(&mut self.copy, wait) {
            let got = match result {
                Taken::Running => return Ok(None),
                Taken::Done(data) => data,
                Taken::Lost => None,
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
            self.paste_part(part, &mapped, size, len);
        }
        while let Some((part, staged)) = self.parts.last() {
            let part = *part;
            let Some(mapped) = staged.map(wait)? else {
                return Ok(None);
            };
            self.paste_part(part, &mapped, size, len);
            drop(mapped);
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

    fn paste_part(&mut self, part: Rect, mapped: &Mapped, size: Size, len: usize) {
        if !self.initialized {
            if self.out.len() != len {
                self.out.resize(len, 0);
            }
            self.initialized = true;
        }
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
                if out.capacity() == 0 {
                    // A fresh grid can request zeroed storage directly. A cleared grid
                    // still owns its buffer, even when a gap must start out black.
                    out = vec![0; len];
                } else if out.len() != len {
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
            self.wake.take(),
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
        __m128i, __m256i, _mm_packus_epi16, _mm_shuffle_epi32, _mm_storeu_si128, _mm256_add_epi16,
        _mm256_castsi256_si128, _mm256_extracti128_si256, _mm256_hadd_epi16, _mm256_loadu_si256,
        _mm256_maddubs_epi16, _mm256_set1_epi8, _mm256_set1_epi16, _mm256_set1_epi32,
        _mm256_srli_epi16, _mm256_xor_si256,
    };

    let blocks = dst.len().min(src.len() / 4) / 16;
    // Multiply the unsigned BT.709 weights by signed channels centred at zero.
    // Even the full sum fits i16: 256 * [-128, 127]. Adding back 128 * 256
    // and the rounding bias gives an unsigned word in 128..=65408.
    let weights = _mm256_set1_epi32(i32::from_le_bytes([19, 183, 54, 0]));
    let centre = _mm256_set1_epi8(i8::MIN);
    let bias = _mm256_set1_epi16(i16::MIN + 128);
    for k in 0..blocks {
        // SAFETY: each block reads 64 source bytes and writes 16 destination bytes.
        unsafe {
            let src = src.as_ptr().add(k * 64).cast::<__m256i>();
            let a = _mm256_xor_si256(_mm256_loadu_si256(src), centre);
            let b = _mm256_xor_si256(_mm256_loadu_si256(src.add(1)), centre);
            let sum = _mm256_hadd_epi16(
                _mm256_maddubs_epi16(weights, a),
                _mm256_maddubs_epi16(weights, b),
            );
            let y = _mm256_srli_epi16(_mm256_add_epi16(sum, bias), 8);
            // The horizontal add works within each 128-bit lane: groups 0, 2, 1, 3.
            let packed =
                _mm_packus_epi16(_mm256_castsi256_si128(y), _mm256_extracti128_si256(y, 1));
            _mm_storeu_si128(
                dst.as_mut_ptr().add(k * 16).cast::<__m128i>(),
                _mm_shuffle_epi32(packed, 0xD8),
            );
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
/// redundant readback memory traffic.
fn paste_direct(bounds: Rect, pixels: &[u8], pitch: usize) -> (Bitmap, bool) {
    let size = bounds.size();
    let w = size.w as usize;
    let h = size.h as usize;
    let row = w * 4;
    let total = row.saturating_mul(h);
    let mut bgra: Vec<u8> = Vec::with_capacity(total);
    let mut lit = false;
    let mut copy = |dst: &mut [MaybeUninit<u8>], src: &[u8]| {
        if lit {
            copy_opaque_row::<false>(dst, src);
        } else {
            lit = copy_opaque_row::<true>(dst, src) & 0x00ff_ffff != 0;
        }
    };
    let mut written = 0usize;
    if row > 0 && pitch >= row {
        let spare = bgra.spare_capacity_mut();
        let contiguous = pitch == row && pixels.len() >= total && spare.len() >= total;
        let mut y = 0;
        'bands: while y < h {
            let band = BAND.min(h - y);
            if contiguous {
                let (from, to) = (y * row, (y + band) * row);
                copy(&mut spare[from..to], &pixels[from..to]);
                written = to;
            } else {
                for i in y..y + band {
                    let Some(src) = pixels.get(i * pitch..i * pitch + row) else {
                        break 'bands;
                    };
                    let Some(dst) = spare.get_mut(written..written + row) else {
                        break 'bands;
                    };
                    copy(dst, src);
                    written += row;
                }
            }
            y += band;
        }
        // SAFETY: `written` bytes in `bgra`'s spare capacity (starting at 0, bounded by
        // `total <= bgra.capacity()`) were just initialised above.
        unsafe { bgra.set_len(written) };
    }
    if bgra.len() < total {
        bgra.resize(total, 0);
    }
    (Bitmap { size, bgra }, lit)
}

/// Copies `pixels`, BGRA rows covering `part` and `pitch` bytes apart, into `out`, which
/// covers `bounds`, and makes them opaque: the only copy of the pixels on the way. `part`
/// lies inside `bounds`. True when a copied pixel is not black.
fn paste(out: &mut Bitmap, bounds: Rect, part: Rect, pixels: &[u8], pitch: usize) -> bool {
    let row = part.width() as usize * 4;
    let stride = out.size.w as usize * 4;
    let (Ok(x), Ok(y0)) = (
        usize::try_from(part.left - bounds.left),
        usize::try_from(part.top - bounds.top),
    ) else {
        return false;
    };
    if row == 0 || pitch < row {
        return false;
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
    for i in 0..part.height() as usize {
        let start = (y0 + i) * stride + x * 4;
        let (Some(src), Some(dst)) = (
            pixels.get(i * pitch..i * pitch + row),
            out.bgra.get_mut(start..start + row),
        ) else {
            break;
        };
        opaque(dst, src, &mut colour);
    }
    colour & !ALPHA != 0
}

/// Clears pixels outside `path` without allocating a second bitmap for the mask.
/// Returns true when at least one kept pixel is not black.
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
mod tests;
