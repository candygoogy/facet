//! The recognition thread: started by [`prepare`] or [`submit`], ended after a while without
//! work, started again by the next.

use std::borrow::Cow;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak, mpsc};

use snip_geometry::{Bitmap, Rect};
use snip_text::Recognised;

use crate::pool::Workers;
use crate::{OcrError, QrHit, read_qr};

/// Recognitions and QR reads so far in this process.
static CALLS: AtomicUsize = AtomicUsize::new(0);

/// A picture to read. The recognition thread prepares [`Job::part`] so the window
/// that asks copies nothing on its own thread.
#[derive(Debug, Clone)]
pub struct Job {
    /// Comes back in [`Done::token`], so the caller can tell whether it still wants the
    /// result.
    pub token: u64,
    /// The picture.
    pub picture: Arc<Bitmap>,
    /// The part of `picture` to read, in its pixels; `None` reads all of it. Words and
    /// codes come back in this part's pixels.
    pub crop: Option<Rect>,
    /// File or paste artwork. A capture's clear pixels instead mark the area outside it.
    pub opened_picture: bool,
    /// Read QR codes too.
    pub qr: bool,
}

impl Job {
    /// Like [`submit_opaque`], but skip this job if its owner drops the last
    /// strong reference to `interest` before recognition starts.
    pub fn submit_while_wanted(self, opaque: bool, interest: Weak<()>, done: Deliver) -> bool {
        Work {
            job: self,
            opaque,
            interest: Some(interest),
            done,
        }
        .queue()
    }

    /// The crop to read. Clear pixels outside a capture are white. Opened artwork
    /// gets a contrasting background. Borrows whole opaque pictures and returns
    /// `None` for an invalid crop or allocation failure.
    pub fn part(&self) -> Option<Cow<'_, Bitmap>> {
        self.part_assuming_opaque(false)
    }

    /// Like [`Job::part`], skipping the full-bitmap transparency scan when `opaque` is true
    /// (for example, a rectangular single-monitor capture whose pixels are known opaque).
    pub fn part_assuming_opaque(&self, opaque: bool) -> Option<Cow<'_, Bitmap>> {
        if !crate::recognise::valid_pixels(&self.picture) {
            return None;
        }
        let whole = Rect {
            left: 0,
            top: 0,
            right: i32::try_from(self.picture.size.w).ok()?,
            bottom: i32::try_from(self.picture.size.h).ok()?,
        };
        let mut part = match self.crop {
            Some(r) if r != whole => Cow::Owned(self.picture.crop(r)?),
            _ => Cow::Borrowed(&*self.picture),
        };
        if opaque {
            return Some(part);
        }
        if self.opened_picture {
            return artwork_for_scan(part, whole);
        }
        match &mut part {
            Cow::Owned(owned) => {
                // Already owned from cropping: whiten transparent pixels in a single pass.
                whiten_transparent(&mut owned.bgra);
            }
            Cow::Borrowed(borrowed) => {
                if let Some(first) = first_transparent_pixel(&borrowed.bgra) {
                    // A retained editor picture can be 1 GiB. Use the fallible crop
                    // allocation for a whole copy too, without changing its source.
                    let mut copy = borrowed.crop(whole)?;
                    whiten_transparent(&mut copy.bgra[first * 4..]);
                    part = Cow::Owned(copy);
                }
            }
        }
        Some(part)
    }
}

/// Compare premultiplied luma with half the alpha to weight visible ink by its
/// coverage. Composite over black for light ink, over white for dark ink.
fn artwork_for_scan(part: Cow<'_, Bitmap>, whole: Rect) -> Option<Cow<'_, Bitmap>> {
    let pixels = part.bgra.as_chunks::<4>().0;
    if pixels.iter().all(|p| p[3] == 255) {
        return Some(part);
    }
    let lightness: i64 = pixels
        .iter()
        .filter(|p| p[3] != 0)
        .map(|&p| 2 * i64::from(snip_geometry::luma_bgra(p)) - i64::from(p[3]))
        .sum();
    let mut scan = match part {
        Cow::Borrowed(source) => source.crop(whole)?,
        Cow::Owned(crop) => crop,
    };
    for pixel in scan.bgra.as_chunks_mut::<4>().0 {
        let alpha = pixel[3];
        let under = if lightness > 0 { 0 } else { 255 - alpha };
        for channel in &mut pixel[..3] {
            *channel = (*channel).min(alpha) + under;
        }
        pixel[3] = 255;
    }
    Some(Cow::Owned(scan))
}

/// Index (in pixels) of the first BGRA pixel whose alpha byte is 0, or `None`.
fn first_transparent_pixel(bgra: &[u8]) -> Option<usize> {
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: runtime-checked AVX2 support above.
            return unsafe { first_transparent_pixel_avx2(bgra) };
        }
        if std::arch::is_x86_feature_detected!("sse2") {
            // SAFETY: runtime-checked SSE2 support above.
            return unsafe { first_transparent_pixel_sse2(bgra) };
        }
    }
    first_transparent_pixel_scalar(bgra)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn first_transparent_pixel_avx2(bgra: &[u8]) -> Option<usize> {
    use std::arch::x86_64::{
        __m256i, _mm256_cmpeq_epi8, _mm256_loadu_si256, _mm256_movemask_epi8, _mm256_setzero_si256,
    };

    const ALPHA_MASK: u32 = 0x8888_8888;
    let blocks = bgra.len() / 32;
    let zero = _mm256_setzero_si256();
    let ptr = bgra.as_ptr();
    for k in 0..blocks {
        // SAFETY: `k < blocks` guarantees `k * 32 + 32 <= bgra.len()`.
        let mask = unsafe {
            let v = _mm256_loadu_si256(ptr.add(k * 32).cast::<__m256i>());
            _mm256_movemask_epi8(_mm256_cmpeq_epi8(v, zero)) as u32 & ALPHA_MASK
        };
        if mask != 0 {
            return Some(k * 8 + (mask.trailing_zeros() / 4) as usize);
        }
    }
    first_transparent_pixel_scalar(&bgra[blocks * 32..]).map(|i| blocks * 8 + i)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
unsafe fn first_transparent_pixel_sse2(bgra: &[u8]) -> Option<usize> {
    use std::arch::x86_64::{
        __m128i, _mm_cmpeq_epi8, _mm_loadu_si128, _mm_movemask_epi8, _mm_setzero_si128,
    };

    const ALPHA_MASK: i32 = 0x8888;
    let blocks = bgra.len() / 16;
    let zero = _mm_setzero_si128();
    let ptr = bgra.as_ptr();
    for k in 0..blocks {
        // SAFETY: `k < blocks` guarantees `k * 16 + 16 <= bgra.len()`.
        let mask = unsafe {
            let v = _mm_loadu_si128(ptr.add(k * 16).cast::<__m128i>());
            (_mm_movemask_epi8(_mm_cmpeq_epi8(v, zero)) & ALPHA_MASK) as u32
        };
        if mask != 0 {
            return Some(k * 4 + (mask.trailing_zeros() / 4) as usize);
        }
    }
    first_transparent_pixel_scalar(&bgra[blocks * 16..]).map(|i| blocks * 4 + i)
}

fn first_transparent_pixel_scalar(bgra: &[u8]) -> Option<usize> {
    bgra.as_chunks::<4>().0.iter().position(|px| px[3] == 0)
}

/// Replaces every BGRA pixel with alpha 0 in `bgra` by opaque white `[0xff; 4]`.
fn whiten_transparent(bgra: &mut [u8]) {
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: runtime-checked AVX2 support above.
            unsafe { whiten_transparent_avx2(bgra) };
            return;
        }
        if std::arch::is_x86_feature_detected!("ssse3") {
            // SAFETY: runtime-checked SSSE3 support above.
            unsafe { whiten_transparent_ssse3(bgra) };
            return;
        }
    }
    whiten_transparent_scalar(bgra);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn whiten_transparent_avx2(bgra: &mut [u8]) {
    use std::arch::x86_64::{
        __m256i, _mm256_cmpeq_epi8, _mm256_loadu_si256, _mm256_movemask_epi8, _mm256_or_si256,
        _mm256_setr_epi8, _mm256_setzero_si256, _mm256_shuffle_epi8, _mm256_storeu_si256,
    };

    const ALPHA_MASK: u32 = 0x8888_8888;
    let blocks = bgra.len() / 32;
    let zero = _mm256_setzero_si256();
    let shuf_a = _mm256_setr_epi8(
        3, 3, 3, 3, 7, 7, 7, 7, 11, 11, 11, 11, 15, 15, 15, 15, 3, 3, 3, 3, 7, 7, 7, 7, 11, 11, 11,
        11, 15, 15, 15, 15,
    );
    let ptr = bgra.as_mut_ptr();
    for k in 0..blocks {
        let off = k * 32;
        // SAFETY: `k < blocks` guarantees `off + 32 <= bgra.len()`.
        unsafe {
            let v = _mm256_loadu_si256(ptr.add(off).cast::<__m256i>());
            let eq = _mm256_cmpeq_epi8(v, zero);
            if (_mm256_movemask_epi8(eq) as u32 & ALPHA_MASK) != 0 {
                let mask = _mm256_shuffle_epi8(eq, shuf_a);
                _mm256_storeu_si256(ptr.add(off).cast::<__m256i>(), _mm256_or_si256(v, mask));
            }
        }
    }
    whiten_transparent_scalar(&mut bgra[blocks * 32..]);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "ssse3")]
unsafe fn whiten_transparent_ssse3(bgra: &mut [u8]) {
    use std::arch::x86_64::{
        __m128i, _mm_cmpeq_epi8, _mm_loadu_si128, _mm_movemask_epi8, _mm_or_si128, _mm_setr_epi8,
        _mm_setzero_si128, _mm_shuffle_epi8, _mm_storeu_si128,
    };

    const ALPHA_MASK: i32 = 0x8888;
    let blocks = bgra.len() / 16;
    let zero = _mm_setzero_si128();
    let shuf_a = _mm_setr_epi8(3, 3, 3, 3, 7, 7, 7, 7, 11, 11, 11, 11, 15, 15, 15, 15);
    let ptr = bgra.as_mut_ptr();
    for k in 0..blocks {
        let off = k * 16;
        // SAFETY: `k < blocks` guarantees `off + 16 <= bgra.len()`.
        unsafe {
            let v = _mm_loadu_si128(ptr.add(off).cast::<__m128i>());
            let eq = _mm_cmpeq_epi8(v, zero);
            if (_mm_movemask_epi8(eq) & ALPHA_MASK) != 0 {
                let mask = _mm_shuffle_epi8(eq, shuf_a);
                _mm_storeu_si128(ptr.add(off).cast::<__m128i>(), _mm_or_si128(v, mask));
            }
        }
    }
    whiten_transparent_scalar(&mut bgra[blocks * 16..]);
}

fn whiten_transparent_scalar(bgra: &mut [u8]) {
    for px in bgra.as_chunks_mut::<4>().0 {
        if px[3] == 0 {
            *px = [0xff; 4];
        }
    }
}

/// Takes what a [`Job`] found: once, and a second time with the codes alone when they were
/// read too late to come with the words ([`Done::qr`]).
pub type Deliver = Box<dyn Fn(Done) + Send>;

/// What a [`Job`] found.
#[derive(Debug, Clone)]
pub struct Done {
    /// The job's token.
    pub token: u64,
    /// The words, or why they could not be read.
    pub text: Result<Recognised, OcrError>,
    /// The QR codes found. A read that takes much longer than the words' has its codes, if
    /// it finds any, delivered on their own later, as a second `Done` of the same token
    /// without words.
    pub qr: Vec<QrHit>,
}

struct Work {
    job: Job,
    opaque: bool,
    interest: Option<Weak<()>>,
    done: Deliver,
}

impl Work {
    fn queue(self) -> bool {
        WORKER.send(0, Request::Read(self), Request::run).is_ok()
    }

    fn run(
        self,
        recognise: impl FnOnce(&Arc<Bitmap>) -> Result<Recognised, OcrError>,
        read: fn(&Bitmap) -> Vec<QrHit>,
    ) {
        self.run_with_grace(recognise, read, QrGrace::DEFAULT);
    }

    fn run_with_grace(
        self,
        recognise: impl FnOnce(&Arc<Bitmap>) -> Result<Recognised, OcrError>,
        read: fn(&Bitmap) -> Vec<QrHit>,
        grace: QrGrace,
    ) {
        // Check once at dequeue, before cropping, whitening or starting QR.
        // An already running scan still delivers its result with its token.
        if self.interest.is_some_and(|owner| owner.upgrade().is_none()) {
            return;
        }
        let deliver = self.done;
        let (done, late) = work_with_grace(self.job, self.opaque, recognise, read, grace);
        let token = done.token;
        deliver(done);
        if let Some(answer) = late {
            // The words have gone first. Let the QR reader report its own
            // result without starting a second thread to wait for it.
            answer.after_words(move |qr| {
                if !qr.is_empty() {
                    deliver(Done {
                        token,
                        text: Ok(Recognised::default()),
                        qr,
                    });
                }
            });
        }
    }
}

/// Queues `job` on the recognition thread, starting it if needed. That thread calls `done`
/// with the first result. A second call with late QR codes can come from either the
/// recognition thread or the QR reader. Post each result to the window's thread without
/// touching the window here. Returns false if the thread cannot start.
pub fn submit(job: Job, done: Deliver) -> bool {
    submit_opaque(job, false, done)
}

/// Like [`submit`], skipping the full-bitmap transparency scan when `opaque` is true.
pub fn submit_opaque(job: Job, opaque: bool, done: Deliver) -> bool {
    Work {
        job,
        opaque,
        interest: None,
        done,
    }
    .queue()
}

/// How many recognitions and QR reads have run in this process.
#[cfg(feature = "test-support")]
pub fn calls() -> usize {
    CALLS.load(Ordering::Relaxed)
}

/// Counts one recognition or QR read, for [`calls`].
pub(crate) fn count_call() {
    CALLS.fetch_add(1, Ordering::Relaxed);
}

/// The recognition thread, which starts on the first job and ends after a while without
/// one, dropping its engine ([`crate::pool`]).
static WORKER: Workers<Request> = Workers::new("snip-ocr");

enum Request {
    Prepare,
    Read(Work),
}

impl Request {
    fn run(self) {
        let Self::Read(work) = self else {
            return crate::worker::prepare();
        };
        let owner = work.interest.clone();
        work.run(
            |b| crate::recognise::recognise_shared(b, owner.as_ref()),
            read_qr,
        );
    }
}

/// Start loading the models while the user draws a text selection. No
/// picture is read. Queue alongside scans so even a quick release can
/// reuse the child as it starts, without waiting on the window thread.
pub fn prepare() {
    if crate::worker::enabled() {
        let _ = WORKER.send(0, Request::Prepare, Request::run);
    }
}

/// Reads `job`'s words with `recognise` and, when the job asks for them, its QR codes on a
/// second thread at the same time (a 4K picture costs ~110 ms of QR reading, which would
/// otherwise add to recognition's time). The codes are read even when the words cannot be,
/// but words wait for them at most [`QR_GRACE`].
#[cfg(test)]
fn work_shared(
    job: Job,
    opaque: bool,
    recognise: impl FnOnce(&Arc<Bitmap>) -> Result<Recognised, OcrError>,
) -> Done {
    work_with(job, opaque, recognise, read_qr).0
}

/// Reads `job`'s words with `recognise` and its codes with `read`, on a second thread at the
/// same time ([`Work::run`]). With the words, where the codes will come when they were not
/// read in time.
#[cfg(test)]
fn work_with(
    job: Job,
    opaque: bool,
    recognise: impl FnOnce(&Arc<Bitmap>) -> Result<Recognised, OcrError>,
    read: fn(&Bitmap) -> Vec<QrHit>,
) -> (Done, Option<QrAnswer>) {
    work_with_grace(job, opaque, recognise, read, QrGrace::DEFAULT)
}

fn work_with_grace(
    mut job: Job,
    mut opaque: bool,
    recognise: impl FnOnce(&Arc<Bitmap>) -> Result<Recognised, OcrError>,
    read: fn(&Bitmap) -> Vec<QrHit>,
    qr_grace_budget: QrGrace,
) -> (Done, Option<QrAnswer>) {
    // The overlay hands off its entire readback. Whiten it once after dequeue, before
    // sharing with QR. A retained editor image still uses the copy-on-write path below.
    if !opaque
        && !job.opened_picture
        && job.crop.is_none()
        && let Some(picture) = Arc::get_mut(&mut job.picture)
    {
        whiten_transparent(&mut picture.bgra);
        opaque = true;
    }
    let Some(part) = job.part_assuming_opaque(opaque) else {
        let failed = Done {
            token: job.token,
            text: Err(OcrError::Failed(snip_win::WinError::new(
                "ocr: the part to read lies outside the picture",
                windows::Win32::Foundation::E_INVALIDARG.0,
            ))),
            qr: Vec::new(),
        };
        return (failed, None);
    };
    let shared: Arc<Bitmap> = match part {
        Cow::Borrowed(_) => Arc::clone(&job.picture),
        Cow::Owned(owned) => Arc::new(owned),
    };
    let qr_read = job.qr.then(|| start_qr(&shared, read));
    let text = recognise(&shared);
    let mut late = None;
    let qr = match qr_read {
        Some(QrRead::Thread(answer)) => {
            // Words never wait long for the codes: past the grace the read is left to finish
            // on its own (bounded by `qr::MAX_FINDERS`) and its codes come after. Without
            // words nobody waits for those, and "nothing found" must not be said too soon.
            let grace = qr_grace_budget.for_text(&text);
            answer.codes.recv_timeout(grace).unwrap_or_else(|e| {
                tracing::warn!(
                    token = job.token,
                    ?e,
                    "scan: QR read not done; the words go first"
                );
                late = Some(answer);
                Vec::new()
            })
        }
        // No second thread: read here, after the words, rather than not at all.
        Some(QrRead::Here) => read(&shared),
        Some(QrRead::Busy) | None => Vec::new(),
    };
    let done = Done {
        token: job.token,
        text,
        qr,
    };
    (done, late)
}

#[derive(Clone, Copy)]
struct QrGrace {
    with_words: std::time::Duration,
    alone: std::time::Duration,
}

impl QrGrace {
    const DEFAULT: Self = Self {
        with_words: QR_GRACE,
        alone: QR_GRACE_ALONE,
    };

    fn for_text(self, text: &Result<Recognised, OcrError>) -> std::time::Duration {
        if text.as_ref().is_ok_and(|t| !t.is_empty()) {
            self.with_words
        } else {
            self.alone
        }
    }
}

#[cfg(test)]
fn qr_grace(text: &Result<Recognised, OcrError>) -> std::time::Duration {
    QrGrace::DEFAULT.for_text(text)
}

/// How long after the words are read their delivery may wait for the QR codes. A 4K
/// picture's codes take ~110 ms, read while the words are, so they are almost always in
/// before the words.
pub(crate) const QR_GRACE: std::time::Duration = std::time::Duration::from_millis(400);

/// The same when no words were found or they could not be read: longer than the heaviest
/// read let through takes (about a second), and still an end.
const QR_GRACE_ALONE: std::time::Duration = std::time::Duration::from_secs(3);

/// How many QR reads left behind past [`QR_GRACE`] may still be running before no new
/// one starts: each holds a core until it ends.
const QR_LEFT_BEHIND: usize = 2;

/// QR reads running on their own thread now.
static QR_RUNNING: AtomicUsize = AtomicUsize::new(0);

/// The QR reader either sends to the waiting recognition thread or, after
/// the grace period, to the job's recipient. Serialise the handoff so codes
/// arriving while the words are delivered cannot fall between the two.
struct QrAnswer {
    codes: mpsc::Receiver<Vec<QrHit>>,
    late: Arc<Mutex<Option<LateQr>>>,
}

type LateQr = Box<dyn FnOnce(Vec<QrHit>) + Send>;

impl QrAnswer {
    fn channel() -> (Self, impl FnOnce(Vec<QrHit>) + Send + 'static) {
        let (send, codes) = mpsc::channel();
        let late = Arc::new(Mutex::new(None::<LateQr>));
        let recipient = Arc::clone(&late);
        let finish = move |qr| {
            let mut slot = recipient.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(deliver) = slot.take() {
                drop(slot);
                deliver(qr);
            } else {
                let _ = send.send(qr);
            }
        };
        (Self { codes, late }, finish)
    }

    fn after_words(self, deliver: impl FnOnce(Vec<QrHit>) + Send + 'static) {
        let mut slot = self.late.lock().unwrap_or_else(PoisonError::into_inner);
        match self.codes.try_recv() {
            Ok(qr) => {
                drop(slot);
                deliver(qr);
            }
            Err(mpsc::TryRecvError::Empty) => *slot = Some(Box::new(deliver)),
            Err(mpsc::TryRecvError::Disconnected) => {}
        }
    }
}

/// How a job's QR codes are being read.
enum QrRead {
    /// On their own thread, which answers here.
    Thread(QrAnswer),
    /// No thread could start: read after the words.
    Here,
    /// Too many reads left behind still run: not read this time.
    Busy,
}

/// Starts reading `picture`'s QR codes with `read` on a thread of their own, while the
/// words are read.
fn start_qr(picture: &Arc<Bitmap>, read: fn(&Bitmap) -> Vec<QrHit>) -> QrRead {
    if QR_RUNNING.load(Ordering::Acquire) > QR_LEFT_BEHIND {
        tracing::warn!("scan: earlier QR reads still run; codes not read this time");
        return QrRead::Busy;
    }
    let (answer, finish) = QrAnswer::channel();
    let picture = Arc::clone(picture);
    QR_RUNNING.fetch_add(1, Ordering::AcqRel);
    let spawned = std::thread::Builder::new()
        .name("snip-ocr-qr".into())
        .spawn(move || {
            struct Running;
            impl Drop for Running {
                fn drop(&mut self) {
                    QR_RUNNING.fetch_sub(1, Ordering::AcqRel);
                }
            }
            let running = Running;
            let qr = read(&picture);
            drop(running);
            finish(qr);
        });
    match spawned {
        Ok(_) => QrRead::Thread(answer),
        Err(_) => {
            QR_RUNNING.fetch_sub(1, Ordering::AcqRel);
            QrRead::Here
        }
    }
}

#[cfg(test)]
fn work(job: Job, recognise: impl FnOnce(&Bitmap) -> Result<Recognised, OcrError>) -> Done {
    work_shared(job, false, |b| recognise(b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use qrcodegen::{QrCode, QrCodeEcc};
    use snip_geometry::Size;

    // These jobs share the process-wide QR_RUNNING limit. Concurrent tests
    // can otherwise make an unrelated scan return Busy before it reads a code.
    static QR_WORKER: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// A white picture with a code for `text`, 4-pixel modules, 16 pixels of quiet zone.
    fn code_picture(text: &str) -> Bitmap {
        let Ok(code) = QrCode::encode_text(text, QrCodeEcc::Medium) else {
            return Bitmap {
                size: Size { w: 0, h: 0 },
                bgra: Vec::new(),
            };
        };
        let side = (code.size() + 8) * 4;
        let mut bgra = vec![255; (side * side * 4) as usize];
        for y in 0..side {
            for x in 0..side {
                if code.get_module(x / 4 - 4, y / 4 - 4) {
                    let i = ((y * side + x) * 4) as usize;
                    bgra[i..i + 3].fill(0);
                }
            }
        }
        Bitmap {
            size: Size {
                w: side as u32,
                h: side as u32,
            },
            bgra,
        }
    }

    #[test]
    fn a_truncated_picture_cannot_supply_a_crop_even_if_the_first_row_fits() {
        let job = Job {
            token: 1,
            picture: Arc::new(Bitmap {
                size: Size { w: 40, h: 40 },
                bgra: vec![255; 160],
            }),
            crop: Some(Rect {
                left: 0,
                top: 0,
                right: 40,
                bottom: 1,
            }),
            opened_picture: false,
            qr: false,
        };
        assert!(job.part().is_none());
    }

    #[test]
    fn cancelled_queue_entry_skips_recognition_and_qr() {
        use std::sync::mpsc;

        let _worker = QR_WORKER.lock().unwrap();
        let (queue, jobs) = mpsc::channel::<Work>();
        let (entered, started) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let (send, results) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let mut calls = Vec::new();
            for work in jobs {
                work.run(
                    |picture| {
                        let id = picture.bgra[0];
                        calls.push(id);
                        if id == b'A' {
                            entered.send(()).unwrap();
                            gate.recv().unwrap();
                        }
                        Ok(Recognised::default())
                    },
                    read_qr,
                );
            }
            calls
        });
        let enqueue = |id| {
            let owner = Arc::new(());
            let mut picture = code_picture("queued");
            picture.bgra[0] = id;
            let send = send.clone();
            queue
                .send(Work {
                    job: Job {
                        token: 1,
                        picture: Arc::new(picture),
                        crop: None,
                        opened_picture: false,
                        qr: true,
                    },
                    opaque: true,
                    interest: Some(Arc::downgrade(&owner)),
                    done: Box::new(move |done| send.send((id, done.qr.len())).unwrap()),
                })
                .unwrap();
            owner
        };
        let a = enqueue(b'A');
        started
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        drop(a); // Already running, so A still finishes.
        drop(enqueue(b'B'));
        let _c = enqueue(b'C'); // Same token, different owner.
        drop(queue);
        release.send(()).unwrap();
        assert_eq!(worker.join().unwrap(), b"AC");
        assert_eq!(
            results.try_iter().collect::<Vec<_>>(),
            [(b'A', 1), (b'C', 1)]
        );
    }

    #[test]
    fn qr_is_read_when_recognition_fails() {
        let _worker = QR_WORKER.lock().unwrap();
        let job = Job {
            token: 3,
            picture: Arc::new(code_picture("https://example.com/no-language")),
            crop: None,
            opened_picture: false,
            qr: true,
        };
        let done = work(job, |_| Err(OcrError::NoLanguage));
        assert_eq!(done.token, 3);
        assert_eq!(done.text, Err(OcrError::NoLanguage));
        let texts: Vec<&str> = done.qr.iter().map(|h| h.text.as_str()).collect();
        assert_eq!(texts, ["https://example.com/no-language"]);
    }

    /// Lets [`stuck_read`] end.
    static RELEASE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    /// A QR read that does not end until the test lets it.
    fn stuck_read(_: &Bitmap) -> Vec<QrHit> {
        while !RELEASE.load(Ordering::Acquire) {
            std::thread::park_timeout(std::time::Duration::from_millis(20));
        }
        Vec::new()
    }

    /// One word, for a picture whose words were read.
    fn a_word() -> Recognised {
        Recognised {
            lines: vec![snip_text::Line {
                words: vec![snip_text::Word {
                    text: "word".to_owned(),
                    ..Default::default()
                }],
            }],
        }
    }

    #[test]
    fn codes_on_either_side_of_the_handoff_are_delivered_once() {
        for already_read in [true, false] {
            let (send, got) = mpsc::channel();
            let deliver = move |qr: Vec<QrHit>| send.send(qr.len()).unwrap();
            let (answer, finish) = QrAnswer::channel();
            let hits = vec![QrHit {
                text: "example".to_owned(),
                rect: Rect::default(),
            }];
            if already_read {
                finish(hits);
                answer.after_words(deliver);
            } else {
                answer.after_words(deliver);
                assert_eq!(got.try_recv(), Err(mpsc::TryRecvError::Empty));
                finish(hits);
            }
            assert_eq!(got.try_recv(), Ok(1));
            assert_eq!(got.try_recv(), Err(mpsc::TryRecvError::Disconnected));
        }
    }

    /// With words, hold the code until the first delivery. Otherwise let it
    /// through as soon as the recognition result is known.
    #[test]
    fn codes_read_late_come_after_the_words_and_with_no_words_at_once() {
        use std::sync::{Mutex, mpsc};
        use std::time::Duration;

        static NEXT: Mutex<Option<mpsc::Receiver<()>>> = Mutex::new(None);
        fn gated_read(_: &Bitmap) -> Vec<QrHit> {
            let ready = NEXT.lock().unwrap().take().unwrap();
            ready.recv_timeout(Duration::from_secs(10)).unwrap();
            vec![QrHit {
                text: "https://example.com/slow".to_owned(),
                rect: Rect::default(),
            }]
        }

        let _worker = QR_WORKER.lock().unwrap();
        for (words, grace, texts) in [
            (Ok(a_word()), Duration::from_millis(400), vec![0, 1]),
            (Ok(Recognised::default()), Duration::from_secs(3), vec![1]),
            (Err(OcrError::NoLanguage), Duration::from_secs(3), vec![1]),
        ] {
            assert_eq!(qr_grace(&words), grace);
            let (release, ready) = mpsc::channel();
            *NEXT.lock().unwrap() = Some(ready);
            let delivered = release.clone();
            let (tx, rx) = mpsc::channel();
            let work = Work {
                job: Job {
                    token: 11,
                    picture: Arc::new(code_picture("x")),
                    crop: None,
                    opened_picture: false,
                    qr: true,
                },
                opaque: true,
                interest: None,
                done: Box::new(move |done| {
                    tx.send(done).unwrap();
                    let _ = delivered.send(());
                }),
            };
            let answer = words.clone();
            let short = QrGrace {
                with_words: Duration::from_millis(25),
                alone: Duration::from_millis(250),
            };
            work.run_with_grace(
                |_| {
                    if grace == QR_GRACE_ALONE {
                        release.send(()).unwrap();
                    }
                    answer
                },
                gated_read,
                short,
            );
            // Ends when the last sender is gone: nothing more can come.
            let got: Vec<Done> = rx.iter().collect();
            assert_eq!(got.iter().map(|d| d.qr.len()).collect::<Vec<_>>(), texts);
            assert!(got.iter().all(|d| d.token == 11));
            assert_eq!(got[0].text, words);
            assert_eq!(got.last().unwrap().qr[0].text, "https://example.com/slow");
            if got.len() == 2 {
                assert_eq!(got[1].text, Ok(Recognised::default()));
            }
        }
    }

    /// The words are delivered when they are read, not when a QR read that does not end
    /// ends: they wait for it at most the grace.
    #[test]
    fn words_do_not_wait_for_a_qr_read_that_does_not_end() {
        let _worker = QR_WORKER.lock().unwrap();
        RELEASE.store(false, Ordering::Release);
        let job = Job {
            token: 9,
            picture: Arc::new(code_picture("https://example.com/stuck")),
            crop: None,
            opened_picture: false,
            qr: true,
        };
        let short = QrGrace {
            with_words: std::time::Duration::from_millis(25),
            alone: std::time::Duration::from_millis(250),
        };
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(work_with_grace(job, false, |_| Ok(a_word()), stuck_read, short).0);
        });
        // Far past the grace, far short of never.
        let done = rx.recv_timeout(std::time::Duration::from_secs(2));
        RELEASE.store(true, Ordering::Release);
        let done = done.expect("the words waited for the codes");
        assert_eq!(
            (done.token, done.text, done.qr),
            (9, Ok(a_word()), Vec::new())
        );
    }

    #[test]
    fn a_crop_is_read_in_its_own_pixels_with_transparent_pixels_white() {
        let _worker = QR_WORKER.lock().unwrap();
        // The code at 30,20 of a larger, partly transparent picture; the crop is the code
        // and a transparent strip left of it.
        let code = code_picture("https://example.com/crop");
        let side = code.size.w;
        let mut whole = Bitmap::new(Size {
            w: side + 60,
            h: side + 40,
        });
        let stride = whole.size.w as usize * 4;
        for (y, row) in code.bgra.chunks_exact(side as usize * 4).enumerate() {
            let at = (y + 20) * stride + 30 * 4;
            whole.bgra[at..at + row.len()].copy_from_slice(row);
        }
        let crop = Rect {
            left: 20,
            top: 20,
            right: 30 + side as i32,
            bottom: 20 + side as i32,
        };
        let job = Job {
            token: 4,
            picture: Arc::new(whole),
            crop: Some(crop),
            opened_picture: false,
            qr: true,
        };
        let part = job.part().unwrap();
        assert_eq!(part.size, crop.size());
        assert_eq!(
            part.pixel(0, 0),
            Some([0xff; 4]),
            "transparent reads as white"
        );
        assert_eq!(part.pixel(10, 0), code.pixel(0, 0));
        let read = std::sync::Mutex::new(None);
        let done = work(job, |b| {
            *read.lock().unwrap() = Some(b.size);
            Ok(Recognised::default())
        });
        assert_eq!(read.into_inner().unwrap(), Some(crop.size()));
        let alone = read_qr(&code);
        assert_eq!(alone.len(), 1);
        let hits: Vec<(&str, Rect)> = done.qr.iter().map(|h| (h.text.as_str(), h.rect)).collect();
        let moved = Rect {
            left: alone[0].rect.left + 10,
            right: alone[0].rect.right + 10,
            ..alone[0].rect
        };
        assert_eq!(hits, [("https://example.com/crop", moved)]);
    }

    #[test]
    fn an_opaque_picture_read_whole_is_not_copied_and_a_crop_outside_fails() {
        let job = Job {
            token: 5,
            picture: Arc::new(code_picture("x")),
            crop: None,
            opened_picture: false,
            qr: false,
        };
        assert!(matches!(job.part(), Some(Cow::Borrowed(_))));
        let outside = Job {
            crop: Some(Rect {
                left: 0,
                top: 0,
                right: 10_000,
                bottom: 10,
            }),
            ..job
        };
        assert!(outside.part().is_none());
        let done = work(outside, |_| Ok(Recognised::default()));
        assert!(matches!(done.text, Err(OcrError::Failed(_))));
    }

    #[test]
    fn opened_pictures_keep_light_and_dark_ink_visible_for_the_scan_only() {
        let black = [0, 0, 0, 255];
        let white = [255; 4];
        for (ink, background, expected) in [
            (white, [0; 4], black),
            (black, [0, 0, 0, 112], [143, 143, 143, 255]),
            (black, [0; 4], white),
            (black, white, white),
        ] {
            let picture = Arc::new(Bitmap {
                size: Size { w: 2, h: 1 },
                bgra: [ink, background].concat(),
            });
            let job = Job {
                token: 1,
                picture: Arc::clone(&picture),
                crop: None,
                opened_picture: true,
                qr: false,
            };
            let done = work_shared(job, false, |scan| {
                assert_eq!(scan.bgra, [ink, expected].concat());
                assert_eq!(Arc::ptr_eq(scan, &picture), background == white);
                Ok(Recognised::default())
            });
            assert!(done.text.is_ok());
            assert_eq!(picture.bgra, [ink, background].concat());
        }
    }

    #[test]
    fn scan_whitens_unique_pixels_in_place_and_preserves_a_shared_editor_picture() {
        let mut picture = Bitmap::new(Size { w: 17, h: 3 });
        for (i, pixel) in picture.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *pixel = match i % 4 {
                0 => [0; 4],
                1 => [1, 2, 3, 32],
                _ => [9, 8, 7, 255],
            };
        }
        let mut expected = picture.clone();
        whiten_transparent_scalar(&mut expected.bgra);
        for keep in [false, true] {
            let source = Arc::new(picture.clone());
            let bytes = source.bgra.as_ptr();
            let editor = keep.then(|| Arc::clone(&source));
            let job = Job {
                token: 7,
                picture: source,
                crop: None,
                opened_picture: false,
                qr: false,
            };
            let done = work_shared(job, false, |read| {
                assert_eq!(read.as_ref(), &expected);
                assert_eq!(read.bgra.as_ptr() == bytes, !keep);
                Ok(Recognised::default())
            });
            assert!(done.text.is_ok());
            if let Some(editor) = editor {
                assert_eq!(editor.as_ref(), &picture);
            }
        }
    }

    #[test]
    fn opaque_fast_path_skips_transparency_scan_and_shares_arc() {
        let mut with_zero_alpha = Bitmap::new(Size { w: 4, h: 4 });
        with_zero_alpha.bgra[0..4].copy_from_slice(&[10, 20, 30, 0]);
        let picture = Arc::new(with_zero_alpha);
        let job = Job {
            token: 6,
            picture: Arc::clone(&picture),
            crop: None,
            opened_picture: false,
            qr: false,
        };
        // Default path detects alpha==0 and copies/whitens.
        assert!(matches!(job.part(), Some(Cow::Owned(_))));
        // Opaque fast path borrows directly without scanning or copying.
        assert!(matches!(
            job.part_assuming_opaque(true),
            Some(Cow::Borrowed(_))
        ));
        let same_arc = std::sync::atomic::AtomicBool::new(false);
        let done = work_shared(job, true, |shared| {
            same_arc.store(Arc::ptr_eq(shared, &picture), Ordering::Relaxed);
            Ok(Recognised::default())
        });
        assert!(done.text.is_ok());
        assert!(same_arc.load(Ordering::Relaxed));
    }

    /// Each SIMD level of the transparency scan and of the whitening, called directly (so a
    /// PC without AVX2 runs code these tests have run too), must find the first clear pixel
    /// and whiten exactly the positions made clear, even when colour bytes are nonzero.
    #[test]
    fn every_simd_level_of_the_transparency_scan_and_whitening_matches_scalar() {
        type Scan = fn(&[u8]) -> Option<usize>;
        type Whiten = fn(&mut [u8]);
        let mut scans: Vec<(&str, Scan)> = vec![
            ("scalar", first_transparent_pixel_scalar),
            ("dispatch", first_transparent_pixel),
        ];
        let mut whitens: Vec<(&str, Whiten)> = vec![
            ("scalar", whiten_transparent_scalar),
            ("dispatch", whiten_transparent),
        ];
        #[cfg(target_arch = "x86_64")]
        {
            fn scan_sse2(b: &[u8]) -> Option<usize> {
                // SAFETY: SSE2 is part of x86_64.
                unsafe { first_transparent_pixel_sse2(b) }
            }
            scans.push(("sse2", scan_sse2));
            if std::arch::is_x86_feature_detected!("ssse3") {
                fn whiten_ssse3(b: &mut [u8]) {
                    // SAFETY: the caller checked for SSSE3.
                    unsafe { whiten_transparent_ssse3(b) }
                }
                whitens.push(("ssse3", whiten_ssse3));
            }
            if std::arch::is_x86_feature_detected!("avx2") {
                fn scan_avx2(b: &[u8]) -> Option<usize> {
                    // SAFETY: the caller checked for AVX2.
                    unsafe { first_transparent_pixel_avx2(b) }
                }
                fn whiten_avx2(b: &mut [u8]) {
                    // SAFETY: the caller checked for AVX2.
                    unsafe { whiten_transparent_avx2(b) }
                }
                scans.push(("avx2", scan_avx2));
                whitens.push(("avx2", whiten_avx2));
            }
        }
        for pixels in 0usize..=67 {
            // Opaque and translucent pixels, colour bytes of 0 among them (only alpha counts).
            let base: Vec<u8> = (0..pixels)
                .flat_map(|i| [0, (i * 7) as u8, 0, (i % 255 + 1) as u8])
                .collect();
            let check = |clear: &[usize], green: u8| {
                let mut buf = base.clone();
                let mut want = base.clone();
                for &at in clear {
                    buf[at * 4..at * 4 + 4].copy_from_slice(&[10, green, 30, 0]);
                    want[at * 4..at * 4 + 4].fill(255);
                }
                for (name, scan) in &scans {
                    assert_eq!(
                        scan(&buf),
                        clear.first().copied(),
                        "scan {name}: {pixels} pixels, {clear:?}"
                    );
                }
                for (name, whiten) in &whitens {
                    let mut got = buf.clone();
                    whiten(&mut got);
                    assert_eq!(got, want, "whiten {name}: {pixels} pixels, {clear:?}");
                }
            };
            check(&[], 0);
            for p in 0..pixels {
                check(&[p], 0);
                // Also try all nonzero colour bytes at the SIMD boundaries and tails.
                if matches!(pixels, 1 | 3..=5 | 7..=9 | 15..=17 | 31..=33 | 67) {
                    check(&[p], 20);
                }
                for q in [p + 3, p + 9] {
                    if q < pixels {
                        check(&[p, q], 0);
                    }
                }
            }
        }
    }
}
