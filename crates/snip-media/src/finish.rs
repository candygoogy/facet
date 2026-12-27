//! At Stop: the fragmented MP4 finished in place (V1), so the clip seeks exactly without the
//! copy of every sample that [`crate::remux`] makes. The plain sample tables are built from
//! the fragments' headers (`moof`: `tfhd`, `tfdt`, `trun`, with the `trex` defaults) and
//! appended as a new `moov`; the sample data never moves, so the cost is the index only.
//!
//! The write order keeps a file that plays at every point, should the process or the PC stop:
//! 1. **Append** the plain `moov` after the last box, flush. Readers take the first `moov`,
//!    the fragmented one, and play the fragments as before; the second `moov` is skipped.
//! 2. **Size**: the 64-bit size of one `mdat` that spans from the `pdin` box (20 bytes, right
//!    before the fragmented `moov`) to the plain `moov`, written into the `pdin`'s contents,
//!    flush. Still `pdin` to any reader.
//! 3. **Commit**: the `pdin`'s size and type become "64-bit size follows" and `mdat` (one
//!    8-byte write in the file's first sector), flush. The fragmented `moov`, every fragment
//!    and the `mfra` are now inside that `mdat`, which readers pass over: the file reads as
//!    `ftyp`, `uuid`, `mdat`, `moov`, the layout the copy writes. Should that write tear, it
//!    leaves either a `pdin` that spans the same bytes (plays as the finished file) or a
//!    20-byte `mdat` before the untouched fragmented file (plays as before).
//!
//! A later pass on a file a crash left after step 1 or 2 cuts the appended `moov` off and
//! starts again. Only files as Facet's recorder writes them are taken (Media Foundation's
//! fragmented MP4 sink: `pdin` before the `moov`, H.264 and AAC, sizes and offsets in the
//! fragments, no edit lists); anything else is refused untouched and the caller copies it
//! with Media Foundation.

use std::fs::{File, OpenOptions};
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::path::Path;
use std::time::Instant;

use crate::mp4box::{Malformed, Reader, children, for_each_child, header_timescale, only};

/// Why the pass did not finish the file.
#[derive(Debug)]
pub(crate) enum InPlace {
    /// Already a plain MP4 (one `moov` without `mvex`, no `moof`); untouched.
    AlreadyPlain,
    /// Not a file this pass knows; untouched.
    Refused(String),
    /// The disk lacks room for the index (its bytes); untouched.
    NoRoom(u64),
    /// Given up before the commit; the file as it was.
    Cancelled,
    /// A read or write failed. `committed`: the plain `moov` already rules (the file plays as
    /// a plain MP4); else the file is the fragmented one as it was.
    Failed {
        error: std::io::Error,
        committed: bool,
    },
}

impl From<Malformed> for InPlace {
    fn from(m: Malformed) -> InPlace {
        InPlace::Refused(m.0)
    }
}

impl std::fmt::Display for InPlace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            InPlace::AlreadyPlain => write!(f, "already a plain MP4"),
            InPlace::Refused(why) => write!(f, "refused: {why}"),
            InPlace::NoRoom(n) => write!(f, "no room for the {n} byte index"),
            InPlace::Cancelled => write!(f, "cancelled"),
            InPlace::Failed { error, committed } => {
                write!(f, "failed (committed: {committed}): {error}")
            }
        }
    }
}

/// `FILE_SHARE_READ`.
const FILE_SHARE_READ: u32 = 0x1;

/// Whether `tops` of `f` describe a plain MP4 already (one `moov` without `mvex`, no `moof`).
fn is_plain(f: &File, tops: &[Top]) -> bool {
    if tops.iter().any(|t| t.kind == *b"moof") {
        return false;
    }
    let mut moovs = tops.iter().filter(|t| t.kind == *b"moov");
    let (Some(moov), None) = (moovs.next(), moovs.next()) else {
        return false;
    };
    read_box(f, *moov)
        .ok()
        .and_then(|b| {
            children(&b[moov.header_len()..])
                .ok()
                .map(|k| !k.iter().any(|c| c.kind == *b"mvex"))
        })
        .unwrap_or(false)
}

/// Whether the file at `path` is a plain MP4 already (one `moov` without `mvex`, no `moof`),
/// as a pass that ran while this caller waited for the remux lock leaves it.
pub(crate) fn already_plain(path: &Path) -> bool {
    let Ok(f) = File::open(path) else {
        return false;
    };
    let Ok(len) = f.metadata().map(|m| m.len()) else {
        return false;
    };
    let Ok(tops) = scan(&f, len) else {
        return false;
    };
    is_plain(&f, &tops)
}

/// How far a test lets the pass go (the crash-order test stops it after each step).
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum FinishStep {
    /// The plain `moov` appended and flushed.
    Appended,
    /// The spanning `mdat`'s 64-bit size written into the `pdin`.
    Sized,
    /// Done: the `pdin` is the spanning `mdat`.
    Done,
}

fn refuse<T>(why: impl Into<String>) -> Result<T, InPlace> {
    Err(InPlace::Refused(why.into()))
}

/// Finishes the fragmented MP4 at `path` in place. `room(index_bytes)` says whether the disk
/// has room for the index; `cancelled` is asked before the commit.
pub(crate) fn finish_in_place(
    path: &Path,
    room: &dyn Fn(u64) -> bool,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), InPlace> {
    finish_until(path, room, cancelled, FinishStep::Done)
}

/// [`finish_in_place`] stopped after `last`, as a crash there would leave the file. For the
/// crash-order test.
#[doc(hidden)]
pub fn finish_in_place_until(path: &Path, last: FinishStep) -> Result<(), crate::MediaError> {
    finish_until(path, &|_| true, &|| false, last)
        .map_err(|e| crate::MediaError::Encoder(format!("finish in place: {e}")))
}

fn finish_until(
    path: &Path,
    room: &dyn Fn(u64) -> bool,
    cancelled: &dyn Fn() -> bool,
    last: FinishStep,
) -> Result<(), InPlace> {
    let t0 = Instant::now();
    // Shared for reading only: no other writer while the pass runs (a second pass waits
    // for the remux lock, `remux::RemuxLock`; anything else holding the file for writing
    // makes this open fail, and the pass refuses).
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)
        .map_err(|e| InPlace::Refused(format!("cannot open: {e}")))?;
    let len = f
        .metadata()
        .map_err(|e| InPlace::Refused(format!("cannot read: {e}")))?
        .len();
    let tops = scan(&f, len)?;
    if is_plain(&f, &tops) {
        return Err(InPlace::AlreadyPlain);
    }
    let Layout {
        commit,
        moov: frag_moov,
        leftover,
    } = Layout::of(&tops)?;
    if let Some(l) = leftover {
        let bytes = read_box(&f, l)?;
        if children(&bytes[l.header_len()..])?
            .iter()
            .any(|c| c.kind == *b"mvex")
        {
            return refuse("a fragmented moov after the fragments");
        }
    }
    let append_at = leftover.map_or(len, |l| l.start);
    let moov_bytes = read_box(&f, frag_moov)?;
    let head = MoovHead::parse(&moov_bytes[frag_moov.header_len()..])?;
    let mdats: Vec<(u64, u64)> = tops
        .iter()
        .filter(|t| t.kind == *b"mdat" && t.start > frag_moov.start && t.end <= append_at)
        .map(|t| (t.body(), t.end))
        .collect();
    let mut tracks: Vec<Samples> = head
        .tracks
        .iter()
        .map(|h| Samples::new(h.nal_length.is_some()))
        .collect();
    let mut fragments = 0usize;
    let mut moof_buf = Vec::new();
    let mut nal_buf = [0u8; 256];
    let mut checked_sync = vec![0usize; tracks.len()];
    // 16-byte max mdat header plus the 256-byte NAL peek window: one read covers both the
    // fragment header and the first video sync sample that normally sits at the start of mdat.
    const PEEK_AFTER_MOOF: u64 = 16 + 256;
    for (ti, t) in tops.iter().enumerate() {
        if t.kind != *b"moof" || t.end > append_at {
            continue;
        }
        let moof_len = t.end - t.start;
        if moof_len > MAX_HEADER_BOX {
            return refuse("a header box over 64 MB");
        }
        let extra = match tops.get(ti + 1) {
            Some(next) if next.kind == *b"mdat" && next.start == t.end && next.end <= append_at => {
                (next.end - next.start).min(PEEK_AFTER_MOOF) as usize
            }
            _ => 0,
        };
        let moof_len = moof_len as usize;
        moof_buf.resize(moof_len + extra, 0);
        read_exact_at(&f, &mut moof_buf, t.start)
            .map_err(|e| InPlace::Refused(format!("cannot read: {e}")))?;
        read_moof(
            t.start,
            &moof_buf[t.header_len()..moof_len],
            &head,
            &mdats,
            &mut tracks,
        )?;
        let peek = &moof_buf[moof_len..];
        let peek_start = t.end;
        let peek_end = peek_start + extra as u64;
        for ((h, s), checked) in head.tracks.iter().zip(&mut tracks).zip(&mut checked_sync) {
            if let Some(n) = h.nal_length {
                *checked = s.keep_sync_on_idr_only_from(
                    &f,
                    n,
                    *checked,
                    (peek, peek_start, peek_end),
                    &mut nal_buf,
                )?;
            }
        }
        fragments += 1;
    }
    for s in &tracks {
        if s.sizes.is_empty() {
            return refuse("a track without samples");
        }
    }
    let parsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let moov = build_moov(&head, &tracks)?;
    let index = moov.len() as u64;
    if !room(index) {
        return Err(InPlace::NoRoom(index));
    }
    if cancelled() {
        return Err(InPlace::Cancelled);
    }
    let undo = |f: &File, error| {
        let _ = f.set_len(append_at);
        InPlace::Failed {
            error,
            committed: false,
        }
    };

    // 1. Append (cut off the `moov` an interrupted pass left first) and flush.
    let writing = Instant::now();
    let appended = (|| {
        if append_at < len {
            f.set_len(append_at)?;
        }
        write_all_at(&f, &moov, append_at)?;
        f.sync_all()
    })();
    appended.map_err(|e| undo(&f, e))?;
    let append_ms = writing.elapsed().as_secs_f64() * 1000.0;
    if last == FinishStep::Appended {
        return Ok(());
    }
    if cancelled() {
        let _ = f.set_len(append_at);
        return Err(InPlace::Cancelled);
    }
    // 2. The spanning `mdat`'s size, inside the `pdin`.
    let committing = Instant::now();
    let span = append_at - commit.start;
    write_all_at(&f, &span.to_be_bytes(), commit.start + 8)
        .and_then(|()| f.sync_all())
        .map_err(|e| undo(&f, e))?;
    if last == FinishStep::Sized {
        return Ok(());
    }
    // 3. Commit. Should it fail, whether it landed is unknown: both states play.
    let mut header = [0u8; 8];
    header[..4].copy_from_slice(&1u32.to_be_bytes());
    header[4..].copy_from_slice(b"mdat");
    write_all_at(&f, &header, commit.start)
        .and_then(|()| f.sync_all())
        .map_err(|error| InPlace::Failed {
            error,
            committed: true,
        })?;
    let samples: usize = tracks.iter().map(|s| s.sizes.len()).sum();
    tracing::info!(
        samples,
        fragments,
        index_bytes = index,
        parsed_ms,
        append_ms,
        commit_ms = committing.elapsed().as_secs_f64() * 1000.0,
        ms = t0.elapsed().as_secs_f64() * 1000.0,
        "finish in place: done"
    );
    Ok(())
}

fn write_all_at(f: &File, mut buf: &[u8], mut at: u64) -> std::io::Result<()> {
    while !buf.is_empty() {
        let n = f.seek_write(buf, at)?;
        if n == 0 {
            return Err(std::io::ErrorKind::WriteZero.into());
        }
        buf = &buf[n..];
        at += n as u64;
    }
    Ok(())
}

fn read_exact_at(f: &File, mut buf: &mut [u8], mut at: u64) -> std::io::Result<()> {
    while !buf.is_empty() {
        let n = f.seek_read(buf, at)?;
        if n == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        buf = &mut buf[n..];
        at += n as u64;
    }
    Ok(())
}

// --- Top-level boxes -------------------------------------------------------------------

/// A top-level box.
#[derive(Debug, Clone, Copy)]
struct Top {
    kind: [u8; 4],
    start: u64,
    /// The box body always starts 8 or 16 bytes after the start.
    header: u8,
    end: u64,
}

impl Top {
    fn body(&self) -> u64 {
        self.start + u64::from(self.header)
    }

    fn header_len(&self) -> usize {
        usize::from(self.header)
    }
}

const HEADER_WINDOW: usize = 4096;

/// The top-level boxes of the file; refused when a box is unknown or the boxes do not fill
/// the file exactly.
fn scan(f: &File, len: u64) -> Result<Vec<Top>, InPlace> {
    let mut out = Vec::new();
    let mut pos = 0u64;
    // A recorder fragment usually has a short moof immediately followed
    // by mdat. Keep nearby headers from one read, skipping large payloads.
    let mut window = [0; HEADER_WINDOW];
    let mut unread: &[u8] = &[];
    while pos < len {
        if len - pos < 8 {
            return refuse("bytes after the last box");
        }
        let n = (len - pos).min(16) as usize;
        if unread.len() < n {
            let mut take = (len - pos).min(window.len() as u64) as usize;
            read_exact_at(f, &mut window[..take], pos)
                .or_else(|_| {
                    // Only the header itself must be readable.
                    take = n;
                    read_exact_at(f, &mut window[..take], pos)
                })
                .map_err(|e| InPlace::Refused(format!("cannot read: {e}")))?;
            unread = &window[..take];
        }
        let h = &unread[..n];
        let kind = [h[4], h[5], h[6], h[7]];
        let (size, header) = match u32::from_be_bytes([h[0], h[1], h[2], h[3]]) {
            0 => return refuse("a box that runs to the end of the file"),
            1 if n == 16 => (
                u64::from_be_bytes([h[8], h[9], h[10], h[11], h[12], h[13], h[14], h[15]]),
                16,
            ),
            1 => return refuse("a truncated box header"),
            s => (u64::from(s), 8),
        };
        if size < header || size > len - pos {
            return refuse(format!("a box past the end of the file at {pos}"));
        }
        if !matches!(
            &kind,
            b"ftyp" | b"uuid" | b"pdin" | b"moov" | b"moof" | b"mdat" | b"mfra" | b"free" | b"skip"
        ) {
            return refuse(format!(
                "an unknown top-level box {}",
                String::from_utf8_lossy(&kind)
            ));
        }
        out.push(Top {
            kind,
            start: pos,
            header: header as u8,
            end: pos + size,
        });
        let consumed = size.min(unread.len() as u64) as usize;
        unread = &unread[consumed..];
        pos += size;
    }
    Ok(out)
}

/// The boxes the pass works with.
struct Layout {
    /// The box before the fragmented `moov` that becomes the spanning `mdat`: the recorder's
    /// `pdin` (or a 20-byte `mdat`, should a crash have torn the commit's write).
    commit: Top,
    /// The fragmented `moov`, right before the first `moof`.
    moov: Top,
    /// A plain `moov` an interrupted pass appended, the last box: cut off and redone.
    leftover: Option<Top>,
}

impl Layout {
    fn of(tops: &[Top]) -> Result<Layout, InPlace> {
        let Some(first_moof) = tops.iter().position(|t| t.kind == *b"moof") else {
            return refuse("no fragments");
        };
        let (Some(commit), Some(moov)) = (
            first_moof.checked_sub(2).map(|i| tops[i]),
            first_moof.checked_sub(1).map(|i| tops[i]),
        ) else {
            return refuse("no moov before the fragments");
        };
        // A torn commit leaves the `pdin`'s size with the `mdat` type.
        let commit_size = commit.end - commit.start;
        let commit_ok = match &commit.kind {
            b"pdin" => commit_size >= 16,
            b"mdat" => (16..=64).contains(&commit_size),
            _ => false,
        };
        if moov.kind != *b"moov" || !commit_ok {
            return refuse("no pdin and moov before the fragments");
        }
        let rest = &tops[first_moof..];
        let leftover = match rest.iter().position(|t| t.kind == *b"moov") {
            None => None,
            Some(i) if i == rest.len() - 1 => Some(rest[i]),
            Some(_) => return refuse("a moov among the fragments"),
        };
        let fragments = &rest[..rest.len() - usize::from(leftover.is_some())];
        if fragments
            .iter()
            .any(|t| !matches!(&t.kind, b"moof" | b"mdat" | b"mfra"))
            || tops[..first_moof - 2]
                .iter()
                .any(|t| !matches!(&t.kind, b"ftyp" | b"uuid" | b"free" | b"skip"))
        {
            return refuse("an unexpected box order");
        }
        Ok(Layout {
            commit,
            moov,
            leftover,
        })
    }
}

const MAX_HEADER_BOX: u64 = 64 << 20;

fn read_box(f: &File, t: Top) -> Result<Vec<u8>, InPlace> {
    let n = t.end - t.start;
    if n > MAX_HEADER_BOX {
        return refuse("a header box over 64 MB");
    }
    let mut b = vec![0u8; n as usize];
    read_exact_at(f, &mut b, t.start).map_err(|e| InPlace::Refused(format!("cannot read: {e}")))?;
    Ok(b)
}

// --- The fragmented `moov` ---------------------------------------------------------------

/// `trex`: a track's defaults for its fragments.
#[derive(Debug, Clone, Copy)]
struct Trex {
    description: u32,
    duration: u32,
    size: u32,
    flags: u32,
}

/// A track of the fragmented `moov`: the boxes kept as they are, and what the pass needs.
struct TrackHead<'a> {
    id: u32,
    timescale: u32,
    tkhd: &'a [u8],
    mdhd: &'a [u8],
    hdlr: &'a [u8],
    /// `vmhd` or `smhd`.
    media_header: &'a [u8],
    dinf: &'a [u8],
    stsd: &'a [u8],
    /// For H.264: the bytes of each NAL unit's length.
    nal_length: Option<usize>,
    trex: Trex,
}

struct MoovHead<'a> {
    mvhd: &'a [u8],
    timescale: u32,
    tracks: Vec<TrackHead<'a>>,
}

impl<'a> MoovHead<'a> {
    fn parse(body: &'a [u8]) -> Result<MoovHead<'a>, InPlace> {
        let kids = children(body)?;
        for c in &kids {
            if !matches!(&c.kind, b"mvhd" | b"trak" | b"mvex") {
                return refuse(format!(
                    "an unknown box {} in moov",
                    String::from_utf8_lossy(&c.kind)
                ));
            }
        }
        let mvhd = only(&kids, b"mvhd")?;
        let timescale = header_timescale(&mvhd[8..], 12, 20)?;
        let mvex = only(&kids, b"mvex")?;
        let mut trexes = Vec::new();
        for c in children(&mvex[8..])? {
            match &c.kind {
                b"trex" => {
                    let mut r = Reader::new(c.body);
                    r.full()?;
                    let id = r.u32()?;
                    trexes.push((
                        id,
                        Trex {
                            description: r.u32()?,
                            duration: r.u32()?,
                            size: r.u32()?,
                            flags: r.u32()?,
                        },
                    ));
                }
                b"mehd" => {}
                _ => return refuse("an unknown box in mvex"),
            }
        }
        let mut tracks = Vec::new();
        for c in kids.iter().filter(|c| c.kind == *b"trak") {
            let t = TrackHead::parse(c.body, &trexes)?;
            if tracks.iter().any(|o: &TrackHead<'_>| o.id == t.id) {
                return refuse("two tracks with one ID");
            }
            tracks.push(t);
        }
        if tracks.is_empty() || tracks.len() > 2 {
            return refuse("not one or two tracks");
        }
        Ok(MoovHead {
            mvhd,
            timescale,
            tracks,
        })
    }
}

impl<'a> TrackHead<'a> {
    fn parse(body: &'a [u8], trexes: &[(u32, Trex)]) -> Result<TrackHead<'a>, InPlace> {
        let kids = children(body)?;
        if kids.iter().any(|c| !matches!(&c.kind, b"tkhd" | b"mdia")) {
            // An edit list included: Facet's recorder writes none.
            return refuse("an unknown box in trak");
        }
        let tkhd = only(&kids, b"tkhd")?;
        let id = {
            let mut r = Reader::new(&tkhd[8..]);
            let (version, _) = r.full()?;
            r.take(if version == 1 { 16 } else { 8 })?;
            r.u32()?
        };
        let mdia_kids = children(&only(&kids, b"mdia")?[8..])?;
        if mdia_kids
            .iter()
            .any(|c| !matches!(&c.kind, b"mdhd" | b"hdlr" | b"minf"))
        {
            return refuse("an unknown box in mdia");
        }
        let mdhd = only(&mdia_kids, b"mdhd")?;
        let timescale = header_timescale(&mdhd[8..], 12, 20)?;
        let hdlr = only(&mdia_kids, b"hdlr")?;
        let handler = {
            let mut r = Reader::new(&hdlr[8..]);
            r.full()?;
            r.u32()?;
            r.kind()?
        };
        let minf_kids = children(&only(&mdia_kids, b"minf")?[8..])?;
        let (media_header, video) = match &handler {
            b"vide" => (only(&minf_kids, b"vmhd")?, true),
            b"soun" => (only(&minf_kids, b"smhd")?, false),
            _ => return refuse("a track that is neither video nor sound"),
        };
        if minf_kids
            .iter()
            .any(|c| !matches!(&c.kind, b"vmhd" | b"smhd" | b"dinf" | b"stbl"))
        {
            return refuse("an unknown box in minf");
        }
        let dinf = only(&minf_kids, b"dinf")?;
        let stbl_kids = children(&only(&minf_kids, b"stbl")?[8..])?;
        for c in &stbl_kids {
            let mut r = Reader::new(c.body);
            match &c.kind {
                b"stsd" => {}
                b"stts" | b"stsc" | b"stco" | b"co64" | b"stss" | b"ctts" => {
                    r.full()?;
                    if r.u32()? != 0 {
                        return refuse("samples in the fragmented moov");
                    }
                }
                b"stsz" => {
                    r.full()?;
                    r.u32()?;
                    if r.u32()? != 0 {
                        return refuse("samples in the fragmented moov");
                    }
                }
                _ => return refuse("an unknown box in stbl"),
            }
        }
        let stsd = only(&stbl_kids, b"stsd")?;
        let nal_length = sample_entry(stsd, video)?;
        let Some(&(_, trex)) = trexes.iter().find(|(t, _)| *t == id) else {
            return refuse("a track without trex");
        };
        if trex.description != 1 {
            return refuse("a sample description other than the first");
        }
        Ok(TrackHead {
            id,
            timescale,
            tkhd,
            mdhd,
            hdlr,
            media_header,
            dinf,
            stsd,
            nal_length,
            trex,
        })
    }
}

/// Checks the one sample entry: `avc1` (its NAL length size is returned) or `mp4a`.
fn sample_entry(stsd: &[u8], video: bool) -> Result<Option<usize>, InPlace> {
    let mut r = Reader::new(&stsd[8..]);
    r.full()?;
    if r.u32()? != 1 {
        return refuse("not one sample description");
    }
    let entries = children(&stsd[16..])?;
    let [entry] = entries.as_slice() else {
        return refuse("not one sample description");
    };
    match (&entry.kind, video) {
        (b"mp4a", false) => Ok(None),
        (b"avc1", true) => {
            // VisualSampleEntry: 78 bytes of fields, then its boxes.
            let boxes = entry
                .body
                .get(78..)
                .ok_or_else(|| InPlace::Refused("a short avc1 entry".into()))?;
            let avcc = only(&children(boxes)?, b"avcC")?;
            let mut r = Reader::new(&avcc[8..]);
            r.take(4)?;
            Ok(Some(usize::from(r.u8()? & 3) + 1))
        }
        _ => refuse("a codec other than H.264 and AAC"),
    }
}

// --- Fragments ---------------------------------------------------------------------------

/// A track's samples gathered from its fragments.
#[derive(Debug, Default)]
struct Samples {
    /// Run-length encoded sample durations `(count, duration)` for `stts`.
    duration_runs: Vec<(u32, u32)>,
    /// Stored in file byte order so the stsz table can be copied in one go.
    sizes: Vec<[u8; 4]>,
    /// `(0-based sample index, file offset)` for sync samples. Always tracked when
    /// `track_offsets` is true (video tracks needing IDR verification), and lazily backfilled
    /// on non-video tracks only if a non-sync sample appears.
    sync_samples: Vec<(u32, u64)>,
    track_offsets: bool,
    has_non_sync: bool,
    /// Run-length encoded composition time offsets `(count, offset)`; empty while all are 0.
    cto_runs: Vec<(u32, i32)>,
    has_negative_cto: bool,
    /// One chunk per `trun`: its offset and samples.
    chunks: Vec<(u64, u32)>,
    /// The decode time after the last sample.
    time: u64,
}

impl Samples {
    fn new(track_offsets: bool) -> Samples {
        Samples {
            track_offsets,
            ..Samples::default()
        }
    }

    #[inline]
    fn push_duration(&mut self, count: u32, d: u32) {
        if count == 0 {
            return;
        }
        match self.duration_runs.last_mut() {
            Some((n, last)) if *last == d => *n += count,
            _ => self.duration_runs.push((count, d)),
        }
    }

    #[inline]
    fn push_cto(&mut self, sample_idx: u32, count: u32, cto: i32) {
        if count == 0 {
            return;
        }
        if cto == 0 {
            if let Some((n, last)) = self.cto_runs.last_mut() {
                if *last == 0 {
                    *n += count;
                } else {
                    self.cto_runs.push((count, 0));
                }
            }
            return;
        }
        if self.cto_runs.is_empty() && sample_idx > 0 {
            self.cto_runs.push((sample_idx, 0));
        }
        if cto < 0 {
            self.has_negative_cto = true;
        }
        match self.cto_runs.last_mut() {
            Some((n, last)) if *last == cto => *n += count,
            _ => self.cto_runs.push((count, cto)),
        }
    }

    #[inline]
    fn note_sync(&mut self, sample_idx: u32, at: u64, is_sync: bool) {
        if is_sync {
            if self.track_offsets || self.has_non_sync {
                self.sync_samples.push((sample_idx, at));
            }
        } else if !self.has_non_sync {
            self.has_non_sync = true;
            if !self.track_offsets && sample_idx > 0 {
                self.sync_samples.reserve(sample_idx as usize);
                for i in 0..sample_idx {
                    self.sync_samples.push((i, 0));
                }
            }
        }
    }
}

const NON_SYNC: u32 = 0x0001_0000;

fn read_moof(
    moof_start: u64,
    body: &[u8],
    head: &MoovHead<'_>,
    mdats: &[(u64, u64)],
    tracks: &mut [Samples],
) -> Result<(), InPlace> {
    for_each_child(body, |c| match &c.kind {
        b"mfhd" => Ok(()),
        b"traf" => read_traf(moof_start, c.body, head, mdats, tracks),
        _ => refuse("an unknown box in moof"),
    })
}

fn read_traf(
    moof_start: u64,
    body: &[u8],
    head: &MoovHead<'_>,
    mdats: &[(u64, u64)],
    tracks: &mut [Samples],
) -> Result<(), InPlace> {
    let mut tfhd: Option<&[u8]> = None;
    for_each_child(body, |c| {
        if c.kind == *b"tfhd" {
            if tfhd.is_some() {
                return refuse("not exactly one tfhd box");
            }
            tfhd = Some(c.whole);
        }
        Ok(())
    })?;
    let tfhd = tfhd.ok_or_else(|| InPlace::Refused("not exactly one tfhd box".into()))?;
    let mut r = Reader::new(&tfhd[8..]);
    let (_, flags) = r.full()?;
    const KNOWN: u32 = 0x1 | 0x2 | 0x8 | 0x10 | 0x20 | 0x2_0000;
    if flags & !KNOWN != 0 {
        return refuse(format!("tfhd flags {flags:#x}"));
    }
    let id = r.u32()?;
    let Some(i) = head.tracks.iter().position(|t| t.id == id) else {
        return refuse("a fragment of an unknown track");
    };
    let trex = head.tracks[i].trex;
    let base = if flags & 0x1 != 0 {
        r.u64()?
    } else if flags & 0x2_0000 != 0 {
        moof_start
    } else {
        return refuse("a fragment without a base offset");
    };
    if flags & 0x2 != 0 && r.u32()? != 1 {
        return refuse("a sample description other than the first");
    }
    let duration = if flags & 0x8 != 0 {
        r.u32()?
    } else {
        trex.duration
    };
    let size = if flags & 0x10 != 0 {
        r.u32()?
    } else {
        trex.size
    };
    let sample_flags = if flags & 0x20 != 0 {
        r.u32()?
    } else {
        trex.flags
    };
    let s = &mut tracks[i];
    let mut next = base;
    for_each_child(body, |c| match &c.kind {
        b"tfhd" => Ok(()),
        b"tfdt" => {
            let mut r = Reader::new(c.body);
            let t = match r.full()?.0 {
                0 => u64::from(r.u32()?),
                1 => r.u64()?,
                _ => return refuse("an unknown tfdt version"),
            };
            if t != s.time {
                return refuse("a fragment's decode time apart from its samples'");
            }
            Ok(())
        }
        b"trun" => {
            let start;
            (start, next) =
                read_trun(c.body, base, next, (duration, size, sample_flags), mdats, s)?;
            if next > start && !inside_mdat(mdats, start, next) {
                return refuse("samples outside the media data");
            }
            Ok(())
        }
        _ => refuse("an unknown box in traf"),
    })
}

/// Adds one `trun`'s samples to `s`; gives where their data starts and ends.
fn read_trun(
    body: &[u8],
    base: u64,
    next: u64,
    (duration, size, sample_flags): (u32, u32, u32),
    mdats: &[(u64, u64)],
    s: &mut Samples,
) -> Result<(u64, u64), InPlace> {
    let mut r = Reader::new(body);
    let (version, flags) = r.full()?;
    const KNOWN: u32 = 0x1 | 0x4 | 0x100 | 0x200 | 0x400 | 0x800;
    if flags & !KNOWN != 0 || version > 1 {
        return refuse(format!("trun version {version} flags {flags:#x}"));
    }
    let count = r.u32()?;
    let mut at = if flags & 0x1 != 0 {
        let off = r.u32()? as i32;
        base.checked_add_signed(i64::from(off))
            .ok_or_else(|| InPlace::Refused("a negative data offset".into()))?
    } else {
        next
    };
    let first_flags = if flags & 0x4 != 0 {
        Some(r.u32()?)
    } else {
        None
    };
    let per_sample = [0x100, 0x200, 0x400, 0x800]
        .iter()
        .filter(|&&b| flags & b != 0)
        .count()
        * 4;
    if (count as usize).saturating_mul(per_sample) > r.rest() {
        return refuse("a trun shorter than its samples");
    }
    let base_idx =
        u32::try_from(s.sizes.len()).map_err(|_| InPlace::Refused("over 2^32 samples".into()))?;
    if base_idx.checked_add(count).is_none() {
        return refuse("over 2^32 samples");
    }
    // Without per-sample sizes nothing above bounds `count`, and a corrupted one would build
    // tables of billions of samples.
    if flags & 0x200 == 0 && count > 0 && !default_sized_fit(mdats, at, count, size) {
        return refuse("samples outside the media data");
    }
    let start = at;
    if count > 0 {
        s.chunks.push((at, count));
    }
    s.sizes.reserve(count as usize);
    let has_dur = flags & 0x100 != 0;
    let has_size = flags & 0x200 != 0;
    let has_flags = flags & 0x400 != 0;
    let has_cto = flags & 0x800 != 0;
    if !has_dur {
        s.push_duration(count, duration);
        s.time += u64::from(duration) * u64::from(count);
    }
    if !has_cto {
        s.push_cto(base_idx, count, 0);
    }
    if !has_dur
        && has_size
        && !has_flags
        && !has_cto
        && first_flags.is_none()
        && sample_flags & NON_SYNC == 0
        && !s.track_offsets
        && !s.has_non_sync
    {
        // A trun has at most u32::MAX sizes, each a u32. Their sum fits
        // in u64, but adding it to a damaged base offset may not.
        let words = r.take(count as usize * 4)?.as_chunks::<4>().0;
        let bytes: u64 = words
            .iter()
            .map(|&v| u64::from(u32::from_be_bytes(v)))
            .sum();
        at = at
            .checked_add(bytes)
            .ok_or_else(|| InPlace::Refused("samples outside the media data".into()))?;
        s.sizes.extend_from_slice(words);
        return Ok((start, at));
    }
    for k in 0..count {
        let idx = base_idx + k;
        if has_dur {
            let d = r.u32()?;
            s.push_duration(1, d);
            s.time += u64::from(d);
        }
        let n = if has_size { r.u32()? } else { size };
        let mut fl = if has_flags { r.u32()? } else { sample_flags };
        if k == 0
            && let Some(f) = first_flags
        {
            fl = f;
        }
        if has_cto {
            let v = r.u32()?;
            let cto = if version == 0 {
                i32::try_from(v)
                    .map_err(|_| InPlace::Refused("a composition offset over 2^31".into()))?
            } else {
                v as i32
            };
            s.push_cto(idx, 1, cto);
        }
        s.sizes.push(n.to_be_bytes());
        s.note_sync(idx, at, fl & NON_SYNC == 0);
        at = at
            .checked_add(u64::from(n))
            .ok_or_else(|| InPlace::Refused("samples outside the media data".into()))?;
    }
    Ok((start, at))
}

/// Whether `count` samples of `size` bytes each, from `at`, can be real: they lie in one
/// `mdat` (as `read_traf` checks after reading them), or, being empty, number no more than
/// the file's bytes up to the end of its media data. Cold: recorder files size every sample.
#[cold]
#[inline(never)]
fn default_sized_fit(mdats: &[(u64, u64)], at: u64, count: u32, size: u32) -> bool {
    if size == 0 {
        return mdats
            .last()
            .is_some_and(|&(_, end)| u64::from(count) <= end);
    }
    at.checked_add(u64::from(count) * u64::from(size))
        .is_some_and(|end| inside_mdat(mdats, at, end))
}

/// Whether `start..end` lies in the contents of one `mdat` (`mdats` sorted, apart).
fn inside_mdat(mdats: &[(u64, u64)], start: u64, end: u64) -> bool {
    let i = mdats.partition_point(|&(body, _)| body <= start);
    i > 0 && end <= mdats[i - 1].1
}

impl Samples {
    /// Clears the sync mark of newly added frames (from `from` onwards) whose first slice is
    /// not an IDR picture, as the copy does (`remux::keep_key_flag_on_idr_only`); a frame this
    /// cannot read keeps its mark. Uses `peek` when the sample head was already read with its
    /// `moof`, avoiding an extra positioned file read.
    fn keep_sync_on_idr_only_from(
        &mut self,
        f: &File,
        nal_length: usize,
        from: usize,
        (peek, peek_start, peek_end): (&[u8], u64, u64),
        buf: &mut [u8; 256],
    ) -> Result<usize, InPlace> {
        let mut write = from;
        for read in from..self.sync_samples.len() {
            let (idx, at) = self.sync_samples[read];
            let size = u64::from(u32::from_be_bytes(self.sizes[idx as usize]));
            let n = size.min(buf.len() as u64);
            let head = if at >= peek_start && at.saturating_add(n) <= peek_end {
                let off = (at - peek_start) as usize;
                &peek[off..off + n as usize]
            } else {
                read_exact_at(f, &mut buf[..n as usize], at)
                    .map_err(|e| InPlace::Refused(format!("cannot read: {e}")))?;
                &buf[..n as usize]
            };
            let first = first_slice(f, head, at, size, nal_length)
                .map_err(|e| InPlace::Refused(format!("cannot read: {e}")))?;
            if first.is_some_and(|t| t != crate::remux::IDR_SLICE) {
                self.has_non_sync = true;
            } else {
                self.sync_samples[write] = (idx, at);
                write += 1;
            }
        }
        self.sync_samples.truncate(write);
        Ok(write)
    }
}

/// The NAL unit type of the first slice in the sample at `at` (`size` bytes, its first bytes
/// in `head`), with `nal_length`-byte lengths. Reads further NAL headers from the file when
/// they lie past `head`.
fn first_slice(
    f: &File,
    head: &[u8],
    at: u64,
    size: u64,
    nal_length: usize,
) -> std::io::Result<Option<u8>> {
    let mut pos = 0u64;
    for _ in 0..64 {
        let need = pos + nal_length as u64 + 1;
        if need > size {
            return Ok(None);
        }
        let mut unit = [0u8; 5];
        let unit = &mut unit[..nal_length + 1];
        match head.get(pos as usize..need as usize) {
            Some(h) => unit.copy_from_slice(h),
            None => read_exact_at(f, unit, at + pos)?,
        }
        let t = unit[nal_length] & 0x1f;
        if (1..=5).contains(&t) {
            return Ok(Some(t));
        }
        let len = unit[..nal_length]
            .iter()
            .fold(0u64, |a, &b| (a << 8) | u64::from(b));
        pos = need - 1 + len;
    }
    Ok(None)
}

// --- The plain `moov` --------------------------------------------------------------------

/// Starts a box of `kind` in `out`; [`close`] fills in its size.
fn open(out: &mut Vec<u8>, kind: &[u8; 4]) -> usize {
    let at = out.len();
    out.extend_from_slice(&[0, 0, 0, 0]);
    out.extend_from_slice(kind);
    at
}

fn close(out: &mut [u8], at: usize) -> Result<(), InPlace> {
    let size =
        u32::try_from(out.len() - at).map_err(|_| InPlace::Refused("an index over 4 GB".into()))?;
    out[at..at + 4].copy_from_slice(&size.to_be_bytes());
    Ok(())
}

fn full_box(out: &mut Vec<u8>, kind: &[u8; 4], version: u8, flags: u32) -> usize {
    let at = open(out, kind);
    out.extend_from_slice(&((u32::from(version) << 24) | flags).to_be_bytes());
    at
}

fn put32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_be_bytes());
}

/// Appends a copy of the header box `b` (`mvhd`, `tkhd`, `mdhd`) with its duration set into
/// `out`; the field is at `v0` (32-bit) or `v1` (64-bit) bytes into the contents after version
/// and flags.
fn append_with_duration(
    out: &mut Vec<u8>,
    b: &[u8],
    v0: usize,
    v1: usize,
    duration: u64,
) -> Result<(), InPlace> {
    if b.len() < 12 || b[..4] == 1u32.to_be_bytes() {
        return refuse("a header box with a 64-bit size");
    }
    let at = 12 + if b[8] == 1 { v1 } else { v0 };
    let width = if b[8] == 1 { 8 } else { 4 };
    if at + width > b.len() {
        return refuse("a short header box");
    }
    let start = out.len();
    out.extend_from_slice(b);
    if b[8] == 1 {
        out[start + at..start + at + 8].copy_from_slice(&duration.to_be_bytes());
    } else {
        let d = u32::try_from(duration)
            .map_err(|_| InPlace::Refused("a duration over 32 bits".into()))?;
        out[start + at..start + at + 4].copy_from_slice(&d.to_be_bytes());
    }
    Ok(())
}

fn build_moov(head: &MoovHead<'_>, tracks: &[Samples]) -> Result<Vec<u8>, InPlace> {
    let movie = |t: &TrackHead<'_>, s: &Samples| {
        (u128::from(s.time) * u128::from(head.timescale) + u128::from(t.timescale) / 2)
            / u128::from(t.timescale)
    };
    let mut longest = 0u64;
    let mut capacity = 8 + head.mvhd.len();
    for (t, s) in head.tracks.iter().zip(tracks) {
        longest = longest.max(u64::try_from(movie(t, s)).unwrap_or(u64::MAX));
        // Four containers, the headers copied as-is, and the sample tables.
        capacity += 4 * 8
            + t.tkhd.len()
            + t.mdhd.len()
            + t.hdlr.len()
            + t.media_header.len()
            + t.dinf.len()
            + t.stsd.len()
            + sample_table_bytes(s);
    }
    let mut out = Vec::with_capacity(capacity);
    let moov = open(&mut out, b"moov");
    // mvhd: duration after creation and modification times and the timescale.
    append_with_duration(&mut out, head.mvhd, 12, 20, longest)?;
    for (t, s) in head.tracks.iter().zip(tracks) {
        let trak = open(&mut out, b"trak");
        // tkhd: after the times, the track ID and a reserved word.
        let d = u64::try_from(movie(t, s)).unwrap_or(u64::MAX);
        append_with_duration(&mut out, t.tkhd, 16, 24, d)?;
        let mdia = open(&mut out, b"mdia");
        append_with_duration(&mut out, t.mdhd, 12, 20, s.time)?;
        out.extend_from_slice(t.hdlr);
        let minf = open(&mut out, b"minf");
        out.extend_from_slice(t.media_header);
        out.extend_from_slice(t.dinf);
        let stbl = open(&mut out, b"stbl");
        out.extend_from_slice(t.stsd);
        sample_tables(&mut out, s)?;
        close(&mut out, stbl)?;
        close(&mut out, minf)?;
        close(&mut out, mdia)?;
        close(&mut out, trak)?;
    }
    close(&mut out, moov)?;
    debug_assert_eq!(out.len(), capacity);
    Ok(out)
}

/// Bytes written by [`sample_tables`]. The two optional tables may be absent,
/// and many equal-sized chunks share a single stsc entry.
fn sample_table_bytes(s: &Samples) -> usize {
    let chunk_runs = s.chunks.chunk_by(|a, b| a.1 == b.1).count();
    let wide = s.chunks.iter().any(|&(o, _)| o > u64::from(u32::MAX));
    let mut bytes = 16 + 8 * s.duration_runs.len() // stts
        + 16 + 12 * chunk_runs // stsc
        + 20 + 4 * s.sizes.len() // stsz
        + 16 + s.chunks.len() * if wide { 8 } else { 4 }; // co64 or stco
    if !s.cto_runs.is_empty() {
        bytes += 16 + 8 * s.cto_runs.len();
    }
    if s.has_non_sync {
        bytes += 16 + 4 * s.sync_samples.len();
    }
    bytes
}

/// `stts`, `ctts`, `stsc`, `stsz`, `stco` or `co64`, and `stss`, in the copy's order.
fn sample_tables(out: &mut Vec<u8>, s: &Samples) -> Result<(), InPlace> {
    let count =
        u32::try_from(s.sizes.len()).map_err(|_| InPlace::Refused("over 2^32 samples".into()))?;
    let at = full_box(out, b"stts", 0, 0);
    put32(out, s.duration_runs.len() as u32);
    out.reserve(s.duration_runs.len() * 8);
    for &(n, d) in &s.duration_runs {
        put32(out, n);
        put32(out, d);
    }
    close(out, at)?;
    if !s.cto_runs.is_empty() {
        let at = full_box(out, b"ctts", u8::from(s.has_negative_cto), 0);
        put32(out, s.cto_runs.len() as u32);
        out.reserve(s.cto_runs.len() * 8);
        for &(n, c) in &s.cto_runs {
            put32(out, n);
            put32(out, c as u32);
        }
        close(out, at)?;
    }
    let at = full_box(out, b"stsc", 0, 0);
    let count_at = out.len();
    put32(out, 0);
    let mut stsc_runs = 0u32;
    let mut chunk = 1u32;
    let mut iter = s.chunks.iter().map(|&(_, n)| n).peekable();
    while let Some(per_chunk) = iter.next() {
        let mut chunks = 1u32;
        while iter.peek() == Some(&per_chunk) {
            iter.next();
            chunks += 1;
        }
        put32(out, chunk);
        put32(out, per_chunk);
        put32(out, 1);
        chunk += chunks;
        stsc_runs += 1;
    }
    out[count_at..count_at + 4].copy_from_slice(&stsc_runs.to_be_bytes());
    close(out, at)?;
    let at = full_box(out, b"stsz", 0, 0);
    put32(out, 0);
    put32(out, count);
    out.extend_from_slice(s.sizes.as_flattened());
    close(out, at)?;
    let wide = s.chunks.iter().any(|&(o, _)| o > u64::from(u32::MAX));
    let at = full_box(out, if wide { b"co64" } else { b"stco" }, 0, 0);
    put32(out, s.chunks.len() as u32);
    out.reserve(s.chunks.len() * if wide { 8 } else { 4 });
    if wide {
        for &(o, _) in &s.chunks {
            out.extend_from_slice(&o.to_be_bytes());
        }
    } else {
        for &(o, _) in &s.chunks {
            put32(out, o as u32);
        }
    }
    close(out, at)?;
    if s.has_non_sync {
        let at = full_box(out, b"stss", 0, 0);
        put32(out, s.sync_samples.len() as u32);
        out.reserve(s.sync_samples.len() * 4);
        for &(k, _) in &s.sync_samples {
            put32(out, k + 1);
        }
        close(out, at)?;
    }
    Ok(())
}

// --- Reading a plain file's tables (tests) ----------------------------------------------

/// One sample of a plain MP4 as its tables give it.
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableSample {
    pub decode_time: u64,
    pub duration: u32,
    pub size: u32,
    pub offset: u64,
    pub sync: bool,
    pub cto: i32,
}

/// A track of a plain MP4: its handler (`vide`, `soun`), timescale and samples.
#[doc(hidden)]
#[derive(Debug, Clone)]
pub struct TableTrack {
    pub handler: [u8; 4],
    pub timescale: u32,
    pub samples: Vec<TableSample>,
}

/// The sample tables of the plain MP4 at `path` (its only `moov`), for tests that compare
/// this pass's index with the copy's.
#[doc(hidden)]
pub fn plain_tables(path: &Path) -> Result<Vec<TableTrack>, crate::MediaError> {
    let err = |e: InPlace| crate::MediaError::Encoder(format!("plain tables: {e}"));
    let f = File::open(path).map_err(|e| crate::MediaError::Disk(e.to_string()))?;
    let len = f
        .metadata()
        .map_err(|e| crate::MediaError::Disk(e.to_string()))?
        .len();
    let tops = scan(&f, len).map_err(err)?;
    let moov = tops
        .iter()
        .find(|t| t.kind == *b"moov")
        .ok_or_else(|| err(InPlace::Refused("no moov".into())))?;
    let bytes = read_box(&f, *moov).map_err(err)?;
    let kids = children(&bytes[moov.header_len()..]).map_err(|m| err(m.into()))?;
    let mut out = Vec::new();
    for trak in kids.iter().filter(|c| c.kind == *b"trak") {
        out.push(table_track(trak.body).map_err(err)?);
    }
    Ok(out)
}

fn table_track(body: &[u8]) -> Result<TableTrack, InPlace> {
    let kids = children(body)?;
    let mdia = children(&only(&kids, b"mdia")?[8..])?;
    let timescale = header_timescale(&only(&mdia, b"mdhd")?[8..], 12, 20)?;
    let handler = {
        let mut r = Reader::new(&only(&mdia, b"hdlr")?[12..]);
        r.u32()?;
        r.kind()?
    };
    let minf = children(&only(&mdia, b"minf")?[8..])?;
    let stbl = children(&only(&minf, b"stbl")?[8..])?;
    let entries = |kind: &[u8; 4], width: usize| -> Result<Vec<Vec<u64>>, Malformed> {
        let Some(c) = stbl.iter().find(|c| c.kind == *kind) else {
            return Ok(Vec::new());
        };
        let mut r = Reader::new(c.body);
        r.full()?;
        let n = r.u32()?;
        (0..n)
            .map(|_| {
                (0..width)
                    .map(|_| {
                        if kind == b"co64" {
                            r.u64()
                        } else {
                            r.u32().map(u64::from)
                        }
                    })
                    .collect()
            })
            .collect()
    };
    let durations: Vec<u32> = entries(b"stts", 2)?
        .iter()
        .flat_map(|e| std::iter::repeat_n(e[1] as u32, e[0] as usize))
        .collect();
    let ctts: Vec<i32> = entries(b"ctts", 2)?
        .iter()
        .flat_map(|e| std::iter::repeat_n(e[1] as u32 as i32, e[0] as usize))
        .collect();
    let sizes: Vec<u32> = {
        let c = stbl
            .iter()
            .find(|c| c.kind == *b"stsz")
            .ok_or_else(|| InPlace::Refused("no stsz".into()))?;
        let mut r = Reader::new(c.body);
        r.full()?;
        let fixed = r.u32()?;
        let n = r.u32()?;
        (0..n)
            .map(|_| if fixed != 0 { Ok(fixed) } else { r.u32() })
            .collect::<Result<_, _>>()?
    };
    let sync_list = stbl.iter().any(|c| c.kind == *b"stss");
    let keys: Vec<u64> = entries(b"stss", 1)?.iter().map(|e| e[0]).collect();
    let mut chunk_offsets: Vec<u64> = entries(b"stco", 1)?.iter().map(|e| e[0]).collect();
    if chunk_offsets.is_empty() {
        chunk_offsets = entries(b"co64", 1)?.iter().map(|e| e[0]).collect();
    }
    let stsc = entries(b"stsc", 3)?;
    let mut offsets = Vec::with_capacity(sizes.len());
    let mut i = 0usize;
    for (c, &start) in chunk_offsets.iter().enumerate() {
        let chunk = c as u64 + 1;
        let per = stsc
            .iter()
            .rev()
            .find(|e| e[0] <= chunk)
            .map_or(0, |e| e[1]);
        let mut at = start;
        for _ in 0..per {
            let Some(&n) = sizes.get(i) else { break };
            offsets.push(at);
            at += u64::from(n);
            i += 1;
        }
    }
    let mut t = 0u64;
    let samples = (0..sizes.len())
        .map(|k| {
            let d = durations.get(k).copied().unwrap_or(0);
            let s = TableSample {
                decode_time: t,
                duration: d,
                size: sizes[k],
                offset: offsets.get(k).copied().unwrap_or(u64::MAX),
                sync: !sync_list || keys.binary_search(&(k as u64 + 1)).is_ok(),
                cto: ctts.get(k).copied().unwrap_or(0),
            };
            t += u64::from(d);
            s
        })
        .collect();
    Ok(TableTrack {
        handler,
        timescale,
        samples,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn top(kind: &[u8; 4], start: u64, end: u64) -> Top {
        Top {
            kind: *kind,
            start,
            header: 8,
            end,
        }
    }

    #[test]
    fn only_the_recorder_s_layout_is_taken() {
        let recorder = [
            top(b"ftyp", 0, 24),
            top(b"uuid", 24, 63),
            top(b"pdin", 63, 83),
            top(b"moov", 83, 1239),
            top(b"moof", 1239, 1903),
            top(b"mdat", 1903, 5000),
            top(b"mfra", 5000, 5312),
        ];
        let l = Layout::of(&recorder).unwrap();
        assert_eq!((l.commit.start, l.moov.start), (63, 83));
        assert!(l.leftover.is_none());
        // A plain `moov` an interrupted pass appended is cut off and redone.
        let mut interrupted = recorder.to_vec();
        interrupted.push(top(b"moov", 5312, 6000));
        assert_eq!(
            Layout::of(&interrupted).unwrap().leftover.unwrap().start,
            5312
        );
        // No `pdin` to commit with, or a `moov` among the fragments: refused.
        let mut no_pdin = recorder.to_vec();
        no_pdin[2].kind = *b"free";
        assert!(matches!(Layout::of(&no_pdin), Err(InPlace::Refused(_))));
        let mut mixed = interrupted.clone();
        mixed.swap(6, 7);
        assert!(matches!(Layout::of(&mixed), Err(InPlace::Refused(_))));
        // Not fragmented at all.
        let plain = [
            top(b"ftyp", 0, 24),
            top(b"mdat", 24, 900),
            top(b"moov", 900, 1000),
        ];
        assert!(matches!(Layout::of(&plain), Err(InPlace::Refused(_))));
    }

    #[test]
    fn chunks_past_4_gb_get_64_bit_offsets() {
        let five_gb = 5u64 << 30;
        let mut s = Samples::new(true);
        s.push_duration(3, 1000);
        s.sizes = [10, 20, 30].map(u32::to_be_bytes).to_vec();
        s.note_sync(0, 100, true);
        s.note_sync(1, five_gb, false);
        s.note_sync(2, five_gb + 20, true);
        s.chunks = vec![(100, 1), (five_gb, 2)];
        s.time = 3000;
        let mut out = Vec::new();
        sample_tables(&mut out, &s).unwrap();
        assert_eq!(out.len(), sample_table_bytes(&s));
        let kids = children(&out).unwrap();
        let kinds: Vec<&[u8; 4]> = kids.iter().map(|c| &c.kind).collect();
        assert_eq!(kinds, [b"stts", b"stsc", b"stsz", b"co64", b"stss"]);
        let co64 = kids[3].body;
        assert_eq!(co64[4..8], 2u32.to_be_bytes());
        assert_eq!(co64[16..24], five_gb.to_be_bytes());
        // Chunks of one and two samples; key frames 1 and 3.
        let stsc = kids[1].body;
        assert_eq!(stsc[4..8], 2u32.to_be_bytes());
        assert_eq!(kids[4].body[8..16], [0, 0, 0, 1, 0, 0, 0, 3]);
    }

    #[test]
    fn runs_merge_equal_neighbours_and_match_reference_tables() {
        let mut s = Samples::new(false);
        for (i, &d) in [5u32, 5, 6, 5].iter().enumerate() {
            s.push_duration(1, d);
            s.sizes.push((10 + i as u32).to_be_bytes());
        }
        assert_eq!(s.duration_runs, vec![(2, 5), (1, 6), (1, 5)]);

        // Lazy CTO backfill: leading zeros, positive run, trailing zero, negative value.
        for (i, &c) in [0i32, 0, 100, 100, 0, -50].iter().enumerate() {
            s.push_cto(i as u32, 1, c);
        }
        assert_eq!(s.cto_runs, vec![(2, 0), (2, 100), (1, 0), (1, -50)]);
        assert!(s.has_negative_cto);

        // Lazy sync backfill on a non-video track when a non-sync sample appears late.
        let mut audio = Samples::new(false);
        for (i, &sync) in [true, true, false, true].iter().enumerate() {
            audio.sizes.push(32u32.to_be_bytes());
            audio.push_duration(1, 1024);
            audio.note_sync(i as u32, 0, sync);
        }
        audio.chunks = vec![(100, 2), (164, 2)];
        let mut out = Vec::new();
        sample_tables(&mut out, &audio).unwrap();
        let kids = children(&out).unwrap();
        let stss = kids.iter().find(|c| c.kind == *b"stss").unwrap().body;
        assert_eq!(stss[4..8], 3u32.to_be_bytes());
        assert_eq!(stss[8..20], [0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 4]);
    }

    #[test]
    fn incremental_sample_tables_match_per_sample_reference_across_trun_cases() {
        // Sweep constant/variable durations, positive/negative/zero CTOs, video/audio sync
        // flags and chunk boundaries against a flat per-sample reference table builder.
        for (track_offsets, ctos, syncs, durs, chunks) in [
            (
                true,
                vec![0, 0, 0, 0, 0],
                vec![true, false, false, true, false],
                vec![1000, 1000, 1000, 1000, 1000],
                vec![(100u64, 3u32), (400, 2)],
            ),
            (
                false,
                vec![0, 0, 0, 0],
                vec![true, true, true, true],
                vec![1024, 1024, 1024, 1024],
                vec![(200u64, 2u32), (300, 2)],
            ),
            (
                true,
                vec![0, 500, 500, 0, -250],
                vec![true, false, true, false, false],
                vec![1000, 1001, 1001, 999, 1000],
                vec![(500u64, 1u32), (600, 2), (800, 2)],
            ),
            (
                false,
                vec![10, 10, 0, 0],
                vec![true, false, true, false],
                vec![512, 512, 1024, 1024],
                vec![(5u64 << 30, 2u32), (5u64 << 30 | 64, 2)],
            ),
        ] {
            let mut s = Samples::new(track_offsets);
            for i in 0..durs.len() {
                s.push_duration(1, durs[i]);
                s.push_cto(i as u32, 1, ctos[i]);
                s.sizes.push((40 + i as u32 * 4).to_be_bytes());
                s.note_sync(i as u32, 1000 + i as u64 * 40, syncs[i]);
            }
            s.chunks = chunks.clone();
            let mut got = Vec::new();
            sample_tables(&mut got, &s).unwrap();
            assert_eq!(got.len(), sample_table_bytes(&s));

            // Reference builder using flat Vecs and naive run-length encoding.
            let mut expected = Vec::new();
            let naive_runs = |vals: &[i64]| -> Vec<(u32, i64)> {
                let mut r: Vec<(u32, i64)> = Vec::new();
                for &v in vals {
                    match r.last_mut() {
                        Some((n, last)) if *last == v => *n += 1,
                        _ => r.push((1, v)),
                    }
                }
                r
            };
            let d_runs = naive_runs(&durs.iter().map(|&d| i64::from(d)).collect::<Vec<_>>());
            let at = full_box(&mut expected, b"stts", 0, 0);
            put32(&mut expected, d_runs.len() as u32);
            for (n, d) in d_runs {
                put32(&mut expected, n);
                put32(&mut expected, d as u32);
            }
            close(&mut expected, at).unwrap();
            if ctos.iter().any(|&c| c != 0) {
                let neg = ctos.iter().any(|&c| c < 0);
                let c_runs = naive_runs(&ctos.iter().map(|&c| i64::from(c)).collect::<Vec<_>>());
                let at = full_box(&mut expected, b"ctts", u8::from(neg), 0);
                put32(&mut expected, c_runs.len() as u32);
                for (n, c) in c_runs {
                    put32(&mut expected, n);
                    put32(&mut expected, c as i32 as u32);
                }
                close(&mut expected, at).unwrap();
            }
            let ch_runs = naive_runs(
                &chunks
                    .iter()
                    .map(|&(_, n)| i64::from(n))
                    .collect::<Vec<_>>(),
            );
            let at = full_box(&mut expected, b"stsc", 0, 0);
            put32(&mut expected, ch_runs.len() as u32);
            let mut chunk = 1u32;
            for (cnt, per) in ch_runs {
                put32(&mut expected, chunk);
                put32(&mut expected, per as u32);
                put32(&mut expected, 1);
                chunk += cnt;
            }
            close(&mut expected, at).unwrap();
            let at = full_box(&mut expected, b"stsz", 0, 0);
            put32(&mut expected, 0);
            put32(&mut expected, s.sizes.len() as u32);
            for i in 0..s.sizes.len() {
                put32(&mut expected, 40 + i as u32 * 4);
            }
            close(&mut expected, at).unwrap();
            let wide = chunks.iter().any(|&(o, _)| o > u64::from(u32::MAX));
            let at = full_box(&mut expected, if wide { b"co64" } else { b"stco" }, 0, 0);
            put32(&mut expected, chunks.len() as u32);
            for &(o, _) in &chunks {
                if wide {
                    expected.extend_from_slice(&o.to_be_bytes());
                } else {
                    put32(&mut expected, o as u32);
                }
            }
            close(&mut expected, at).unwrap();
            if syncs.contains(&false) {
                let keys: Vec<u32> = (0..syncs.len() as u32)
                    .filter(|&i| syncs[i as usize])
                    .collect();
                let at = full_box(&mut expected, b"stss", 0, 0);
                put32(&mut expected, keys.len() as u32);
                for k in keys {
                    put32(&mut expected, k + 1);
                }
                close(&mut expected, at).unwrap();
            }
            assert_eq!(got, expected);
        }
    }

    fn clip_path(name: &str) -> (std::path::PathBuf, impl Drop) {
        let dir = Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../target/tmp/snip-video"
        ));
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join(format!("finish-{name}-{}.mp4", std::process::id()));
        struct Gone(std::path::PathBuf);
        impl Drop for Gone {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }
        (path.clone(), Gone(path))
    }

    #[test]
    fn scan_refills_at_a_split_extended_header_and_rejects_a_short_one() {
        let (path, _cleanup) = clip_path("split-header");
        // A 64-bit mdat header with just the first eight bytes in the window.
        let mut bytes = Vec::new();
        let free = open(&mut bytes, b"free");
        bytes.resize(HEADER_WINDOW - 8, 0);
        close(&mut bytes, free).unwrap();
        put32(&mut bytes, 1);
        bytes.extend_from_slice(b"mdat");
        bytes.extend_from_slice(&16u64.to_be_bytes());
        std::fs::write(&path, &bytes).unwrap();
        let file = File::open(&path).unwrap();
        let len = bytes.len() as u64;
        let boxes = scan(&file, len).unwrap();
        assert_eq!(boxes.len(), 2);
        assert_eq!(boxes[0].header_len(), 8);
        assert_eq!(boxes[1].header_len(), 16);
        assert_eq!(boxes[1].body(), len);
        assert_eq!(boxes[1].end, len);
        assert!(matches!(scan(&file, len - 1), Err(InPlace::Refused(_))));
    }

    #[test]
    fn finish_in_place_checks_idr_inside_and_outside_moof_peek() {
        let (path, _cleanup) = clip_path("idr-peek");

        // Build a minimal valid fragmented MP4 with ftyp, pdin, moov (1 video track, avc1,
        // 4-byte NAL lengths), and 2 fragments:
        // - frag 1: sample 0 = IDR inside mdat peek, sample 1 = non-sync, sample 2 = non-IDR
        //   marked sync lying past the 256-byte peek window (forces fallback seek_read).
        // - frag 2: sample 0 = non-IDR marked sync inside mdat peek (cleared using peek).
        let mut f = Vec::new();
        let at = open(&mut f, b"ftyp");
        f.extend_from_slice(b"isom\0\0\x02\0isom");
        close(&mut f, at).unwrap();
        let at = open(&mut f, b"pdin");
        f.extend_from_slice(&[0u8; 12]);
        close(&mut f, at).unwrap();

        let moov = open(&mut f, b"moov");
        let mvhd = full_box(&mut f, b"mvhd", 0, 0);
        put32(&mut f, 0);
        put32(&mut f, 0);
        put32(&mut f, 1000);
        put32(&mut f, 0);
        f.extend_from_slice(&[0u8; 80]);
        close(&mut f, mvhd).unwrap();

        let mvex = open(&mut f, b"mvex");
        let trex = full_box(&mut f, b"trex", 0, 0);
        put32(&mut f, 1);
        put32(&mut f, 1);
        put32(&mut f, 1000);
        put32(&mut f, 0);
        put32(&mut f, NON_SYNC);
        close(&mut f, trex).unwrap();
        close(&mut f, mvex).unwrap();

        let trak = open(&mut f, b"trak");
        let tkhd = full_box(&mut f, b"tkhd", 0, 3);
        put32(&mut f, 0);
        put32(&mut f, 0);
        put32(&mut f, 1);
        put32(&mut f, 0);
        put32(&mut f, 0);
        f.extend_from_slice(&[0u8; 60]);
        close(&mut f, tkhd).unwrap();
        let mdia = open(&mut f, b"mdia");
        let mdhd = full_box(&mut f, b"mdhd", 0, 0);
        put32(&mut f, 0);
        put32(&mut f, 0);
        put32(&mut f, 30_000);
        put32(&mut f, 0);
        put32(&mut f, 0);
        close(&mut f, mdhd).unwrap();
        let hdlr = full_box(&mut f, b"hdlr", 0, 0);
        put32(&mut f, 0);
        f.extend_from_slice(b"vide");
        f.extend_from_slice(&[0u8; 13]);
        close(&mut f, hdlr).unwrap();
        let minf = open(&mut f, b"minf");
        let vmhd = full_box(&mut f, b"vmhd", 0, 1);
        f.extend_from_slice(&[0u8; 8]);
        close(&mut f, vmhd).unwrap();
        let dinf = open(&mut f, b"dinf");
        let dref = full_box(&mut f, b"dref", 0, 0);
        put32(&mut f, 1);
        let url = full_box(&mut f, b"url ", 0, 1);
        close(&mut f, url).unwrap();
        close(&mut f, dref).unwrap();
        close(&mut f, dinf).unwrap();
        let stbl = open(&mut f, b"stbl");
        let stsd = full_box(&mut f, b"stsd", 0, 0);
        put32(&mut f, 1);
        let avc1 = open(&mut f, b"avc1");
        f.extend_from_slice(&[0u8; 78]);
        let avcc = open(&mut f, b"avcC");
        f.extend_from_slice(&[1, 0x64, 0, 0x28, 0xff]); // lengthSizeMinusOne = 3 -> 4 bytes
        close(&mut f, avcc).unwrap();
        close(&mut f, avc1).unwrap();
        close(&mut f, stsd).unwrap();
        close(&mut f, stbl).unwrap();
        close(&mut f, minf).unwrap();
        close(&mut f, mdia).unwrap();
        close(&mut f, trak).unwrap();
        close(&mut f, moov).unwrap();

        let append_frag = |f: &mut Vec<u8>, seq: u32, samples: &[(u32, u32, u8)]| {
            let mut moof = Vec::new();
            let m = open(&mut moof, b"moof");
            let mfhd = full_box(&mut moof, b"mfhd", 0, 0);
            put32(&mut moof, seq);
            close(&mut moof, mfhd).unwrap();
            let traf = open(&mut moof, b"traf");
            let tfhd = full_box(&mut moof, b"tfhd", 0, 0x2_0000);
            put32(&mut moof, 1);
            close(&mut moof, tfhd).unwrap();
            let trun = full_box(&mut moof, b"trun", 0, 0x1 | 0x200 | 0x400);
            put32(&mut moof, samples.len() as u32);
            let off_at = moof.len();
            put32(&mut moof, 0);
            for &(sz, fl, _) in samples {
                put32(&mut moof, sz);
                put32(&mut moof, fl);
            }
            close(&mut moof, trun).unwrap();
            close(&mut moof, traf).unwrap();
            close(&mut moof, m).unwrap();
            let mdat_off = (moof.len() + 8) as u32;
            moof[off_at..off_at + 4].copy_from_slice(&mdat_off.to_be_bytes());
            f.extend_from_slice(&moof);

            let mdat = open(f, b"mdat");
            for &(sz, _, nal_header) in samples {
                let mut payload = vec![0u8; sz as usize];
                payload[..4].copy_from_slice(&(sz - 4).to_be_bytes());
                payload[4] = nal_header;
                f.extend_from_slice(&payload);
            }
            close(f, mdat).unwrap();
        };

        // Frag 1: IDR (inside peek), non-sync (300 B pushes sample 2 past 256-byte peek),
        // non-IDR falsely marked sync (past peek).
        append_frag(
            &mut f,
            1,
            &[(32, 0, 0x65), (300, NON_SYNC, 0x41), (32, 0, 0x41)],
        );
        // Frag 2: non-IDR falsely marked sync (inside peek), IDR past peek.
        append_frag(&mut f, 2, &[(300, 0, 0x41), (32, 0, 0x65)]);

        std::fs::write(&path, &f).unwrap();
        assert!(!already_plain(&path));
        finish_in_place(&path, &|_| true, &|| false).unwrap();
        assert!(already_plain(&path));
        // A second pass on the already-plain file reports `AlreadyPlain` from its single scan
        // without altering the file.
        let plain_bytes = std::fs::read(&path).unwrap();
        assert!(matches!(
            finish_in_place(&path, &|_| true, &|| false),
            Err(InPlace::AlreadyPlain)
        ));
        assert_eq!(std::fs::read(&path).unwrap(), plain_bytes);
        let tables = plain_tables(&path).unwrap();
        assert_eq!(tables.len(), 1);
        let syncs: Vec<bool> = tables[0].samples.iter().map(|s| s.sync).collect();
        assert_eq!(syncs, vec![true, false, false, false, true]);
    }

    #[test]
    fn samples_must_lie_inside_one_mdat() {
        let mdats = [(100, 200), (300, 400)];
        assert!(inside_mdat(&mdats, 100, 200));
        assert!(inside_mdat(&mdats, 310, 400));
        assert!(!inside_mdat(&mdats, 150, 310));
        assert!(!inside_mdat(&mdats, 50, 60));
        assert!(!inside_mdat(&mdats, 390, 401));
    }

    #[test]
    fn audio_sizes_keep_their_file_order_and_advance_the_byte_offset() {
        let trun = [0, 0, 2, 0, 0, 0, 0, 2, 0, 0, 1, 2, 0, 1, 2, 3];
        let mut s = Samples::new(false);
        let run = read_trun(&trun, 0, 20, (1024, 0, 0), &[(20, 70_000)], &mut s);
        assert!(matches!(run, Ok((20, 66_329))));
        assert_eq!(s.sizes.as_flattened(), &trun[8..]);
    }

    #[test]
    fn a_run_of_variable_sizes_cannot_wrap_past_the_end_of_the_file() {
        // A damaged base offset must not turn a nonempty run into an empty
        // or backwards range before the containing mdat is checked.
        let trun = [0, 0, 2, 0, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0, 5];
        for video in [false, true] {
            let mut s = Samples::new(video);
            let run = read_trun(&trun, 0, u64::MAX - 6, (1000, 0, 0), &[(16, 512)], &mut s);
            assert!(matches!(run, Err(InPlace::Refused(_))));
        }
    }

    /// A corrupted trun count without per-sample sizes is refused before any table grows:
    /// sized samples must fit in their mdat, and empty ones may not outnumber the file's
    /// bytes up to the end of its media data.
    #[test]
    fn a_trun_count_past_its_media_data_is_refused_before_tables_grow() {
        let mdats = [(100, 1100)];
        // Version 0, a data offset of 0 from the base, no per-sample fields.
        let trun = |count: u32| {
            let mut b = vec![0, 0, 0, 0x1];
            b.extend_from_slice(&count.to_be_bytes());
            b.extend_from_slice(&0u32.to_be_bytes());
            b
        };
        for (at, count, size, fits) in [
            (100, 10, 100, true),
            (100, 11, 100, false),
            (100, 1100, 0, true),
            // Empty samples take no room: at the mdat's end, as before.
            (1100, 5, 0, true),
            (100, 1101, 0, false),
            (100, 1_000_000, 0, false),
        ] {
            let mut s = Samples::new(true);
            let r = read_trun(&trun(count), at, at, (500, size, 0), &mdats, &mut s);
            if fits {
                assert!(r.is_ok(), "{count} x {size} B at {at} fits");
                assert_eq!(s.sizes.len(), count as usize);
            } else {
                assert!(
                    matches!(r, Err(InPlace::Refused(_))),
                    "{count} x {size} B at {at} refused"
                );
                assert_eq!(s.sizes.capacity(), 0, "{count} x {size} B: no table grew");
            }
        }
    }

    #[test]
    fn children_refuse_a_box_past_its_parent() {
        let mut b = Vec::new();
        b.extend_from_slice(&16u32.to_be_bytes());
        b.extend_from_slice(b"free");
        b.extend_from_slice(&[0; 4]);
        assert!(matches!(children(&b), Err(Malformed(_))));
        b.extend_from_slice(&[0; 4]);
        assert_eq!(children(&b).unwrap().len(), 1);
    }
}
