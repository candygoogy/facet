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

/// Why the pass did not finish the file.
#[derive(Debug)]
pub(crate) enum InPlace {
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

impl std::fmt::Display for InPlace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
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
    let mut moovs = tops.iter().filter(|t| t.kind == *b"moov");
    let (Some(moov), None) = (moovs.next(), moovs.next()) else {
        return false;
    };
    if tops.iter().any(|t| t.kind == *b"moof") {
        return false;
    }
    read_box(&f, *moov)
        .ok()
        .and_then(|b| {
            children(&b[moov.header_len()..])
                .ok()
                .map(|k| !k.iter().any(|c| c.kind == *b"mvex"))
        })
        .unwrap_or(false)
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
        .map(|t| (t.body, t.end))
        .collect();
    let mut tracks: Vec<Samples> = head.tracks.iter().map(|_| Samples::default()).collect();
    let mut fragments = 0usize;
    for t in tops
        .iter()
        .filter(|t| t.kind == *b"moof" && t.end <= append_at)
    {
        let moof = read_box(&f, *t)?;
        read_moof(t.start, &moof[t.header_len()..], &head, &mdats, &mut tracks)?;
        fragments += 1;
    }
    for (h, s) in head.tracks.iter().zip(&mut tracks) {
        if s.sizes.is_empty() {
            return refuse("a track without samples");
        }
        if let Some(n) = h.nal_length {
            s.keep_sync_on_idr_only(&f, n)?;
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
    body: u64,
    end: u64,
}

impl Top {
    fn header_len(&self) -> usize {
        (self.body - self.start) as usize
    }
}

/// The top-level boxes of the file; refused when a box is unknown or the boxes do not fill
/// the file exactly.
fn scan(f: &File, len: u64) -> Result<Vec<Top>, InPlace> {
    let mut out = Vec::new();
    let mut pos = 0u64;
    while pos < len {
        if len - pos < 8 {
            return refuse("bytes after the last box");
        }
        let mut h = [0u8; 16];
        let n = (len - pos).min(16) as usize;
        read_exact_at(f, &mut h[..n], pos)
            .map_err(|e| InPlace::Refused(format!("cannot read: {e}")))?;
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
            body: pos + header,
            end: pos + size,
        });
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

fn read_box(f: &File, t: Top) -> Result<Vec<u8>, InPlace> {
    const MAX: u64 = 64 << 20;
    let n = t.end - t.start;
    if n > MAX {
        return refuse("a header box over 64 MB");
    }
    let mut b = vec![0u8; n as usize];
    read_exact_at(f, &mut b, t.start).map_err(|e| InPlace::Refused(format!("cannot read: {e}")))?;
    Ok(b)
}

// --- Boxes in memory -------------------------------------------------------------------

/// A box inside another: its type, whole bytes and contents.
struct Child<'a> {
    kind: [u8; 4],
    whole: &'a [u8],
    body: &'a [u8],
}

fn children(b: &[u8]) -> Result<Vec<Child<'_>>, InPlace> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while at < b.len() {
        let mut r = Reader::new(&b[at..]);
        let size = r.u32()?;
        let kind = r.kind()?;
        let (size, header) = match size {
            0 => return refuse("a box that runs to the end of its parent"),
            1 => (usize::try_from(r.u64()?).unwrap_or(usize::MAX), 16),
            s => (s as usize, 8),
        };
        if size < header || size > b.len() - at {
            return refuse(format!(
                "a {} box past the end of its parent",
                String::from_utf8_lossy(&kind)
            ));
        }
        out.push(Child {
            kind,
            whole: &b[at..at + size],
            body: &b[at + header..at + size],
        });
        at += size;
    }
    Ok(out)
}

/// The only child of `kind` in `kids`.
fn only<'a>(kids: &[Child<'a>], kind: &[u8; 4]) -> Result<&'a [u8], InPlace> {
    let mut found = kids.iter().filter(|c| c.kind == *kind);
    match (found.next(), found.next()) {
        (Some(c), None) => Ok(c.whole),
        _ => refuse(format!(
            "not exactly one {} box",
            String::from_utf8_lossy(kind)
        )),
    }
}

/// Big-endian reads from a slice; running off its end refuses the file.
struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn new(b: &'a [u8]) -> Reader<'a> {
        Reader { b, at: 0 }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], InPlace> {
        let s = self
            .b
            .get(self.at..self.at.saturating_add(n))
            .ok_or_else(|| InPlace::Refused("a box shorter than its fields".into()))?;
        self.at += n;
        Ok(s)
    }

    fn u8(&mut self) -> Result<u8, InPlace> {
        Ok(self.take(1)?[0])
    }

    fn u32(&mut self) -> Result<u32, InPlace> {
        let s = self.take(4)?;
        Ok(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
    }

    fn u64(&mut self) -> Result<u64, InPlace> {
        let s = self.take(8)?;
        Ok(u64::from_be_bytes([
            s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
        ]))
    }

    fn kind(&mut self) -> Result<[u8; 4], InPlace> {
        let s = self.take(4)?;
        Ok([s[0], s[1], s[2], s[3]])
    }

    /// Version and flags of a full box.
    fn full(&mut self) -> Result<(u8, u32), InPlace> {
        let v = self.u32()?;
        Ok(((v >> 24) as u8, v & 0x00ff_ffff))
    }

    fn rest(&self) -> usize {
        self.b.len() - self.at
    }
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

/// The timescale of an `mvhd` or `mdhd` body: at `v0` bytes in for version 0, `v1` for 1.
fn header_timescale(body: &[u8], v0: usize, v1: usize) -> Result<u32, InPlace> {
    let mut r = Reader::new(body);
    let (version, _) = r.full()?;
    let at = match version {
        0 => v0,
        1 => v1,
        _ => return refuse("an unknown header version"),
    };
    let mut r = Reader::new(body);
    r.take(at)?;
    let ts = r.u32()?;
    if ts == 0 {
        return refuse("a zero timescale");
    }
    Ok(ts)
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
    durations: Vec<u32>,
    sizes: Vec<u32>,
    offsets: Vec<u64>,
    sync: Vec<bool>,
    /// Composition time offsets.
    cto: Vec<i32>,
    /// One chunk per `trun`: its offset and samples.
    chunks: Vec<(u64, u32)>,
    /// The decode time after the last sample.
    time: u64,
}

const NON_SYNC: u32 = 0x0001_0000;

fn read_moof(
    moof_start: u64,
    body: &[u8],
    head: &MoovHead<'_>,
    mdats: &[(u64, u64)],
    tracks: &mut [Samples],
) -> Result<(), InPlace> {
    for c in children(body)? {
        match &c.kind {
            b"mfhd" => {}
            b"traf" => read_traf(moof_start, c.body, head, mdats, tracks)?,
            _ => return refuse("an unknown box in moof"),
        }
    }
    Ok(())
}

fn read_traf(
    moof_start: u64,
    body: &[u8],
    head: &MoovHead<'_>,
    mdats: &[(u64, u64)],
    tracks: &mut [Samples],
) -> Result<(), InPlace> {
    let kids = children(body)?;
    let mut r = Reader::new(&only(&kids, b"tfhd")?[8..]);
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
    for c in &kids {
        match &c.kind {
            b"tfhd" => {}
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
            }
            b"trun" => {
                let start;
                (start, next) = read_trun(c.body, base, next, (duration, size, sample_flags), s)?;
                if next > start && !inside_mdat(mdats, start, next) {
                    return refuse("samples outside the media data");
                }
            }
            _ => return refuse("an unknown box in traf"),
        }
    }
    Ok(())
}

/// Adds one `trun`'s samples to `s`; gives where their data starts and ends.
fn read_trun(
    body: &[u8],
    base: u64,
    next: u64,
    (duration, size, sample_flags): (u32, u32, u32),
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
    let start = at;
    if count > 0 {
        s.chunks.push((at, count));
    }
    for k in 0..count {
        let d = if flags & 0x100 != 0 {
            r.u32()?
        } else {
            duration
        };
        let n = if flags & 0x200 != 0 { r.u32()? } else { size };
        let mut fl = if flags & 0x400 != 0 {
            r.u32()?
        } else {
            sample_flags
        };
        if k == 0
            && let Some(f) = first_flags
        {
            fl = f;
        }
        let cto = if flags & 0x800 != 0 {
            let v = r.u32()?;
            if version == 0 {
                i32::try_from(v)
                    .map_err(|_| InPlace::Refused("a composition offset over 2^31".into()))?
            } else {
                v as i32
            }
        } else {
            0
        };
        s.durations.push(d);
        s.sizes.push(n);
        s.offsets.push(at);
        s.sync.push(fl & NON_SYNC == 0);
        s.cto.push(cto);
        s.time += u64::from(d);
        at += u64::from(n);
    }
    Ok((start, at))
}

/// Whether `start..end` lies in the contents of one `mdat` (`mdats` sorted, apart).
fn inside_mdat(mdats: &[(u64, u64)], start: u64, end: u64) -> bool {
    let i = mdats.partition_point(|&(body, _)| body <= start);
    i > 0 && end <= mdats[i - 1].1
}

impl Samples {
    /// Clears the sync mark of a frame whose first slice is not an IDR picture, as the copy
    /// does (`remux::keep_key_flag_on_idr_only`); a frame this cannot read keeps its mark.
    fn keep_sync_on_idr_only(&mut self, f: &File, nal_length: usize) -> Result<(), InPlace> {
        let mut buf = [0u8; 256];
        for i in 0..self.sizes.len() {
            if !self.sync[i] {
                continue;
            }
            let (at, size) = (self.offsets[i], u64::from(self.sizes[i]));
            let n = size.min(buf.len() as u64) as usize;
            read_exact_at(f, &mut buf[..n], at)
                .map_err(|e| InPlace::Refused(format!("cannot read: {e}")))?;
            let first = first_slice(f, &buf[..n], at, size, nal_length)
                .map_err(|e| InPlace::Refused(format!("cannot read: {e}")))?;
            if first.is_some_and(|t| t != crate::remux::IDR_SLICE) {
                self.sync[i] = false;
            }
        }
        Ok(())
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

/// A copy of the header box `b` (`mvhd`, `tkhd`, `mdhd`) with its duration set; the field is
/// at `v0` (32-bit) or `v1` (64-bit) bytes into the contents after version and flags.
fn with_duration(b: &[u8], v0: usize, v1: usize, duration: u64) -> Result<Vec<u8>, InPlace> {
    if b.len() < 12 || b[..4] == 1u32.to_be_bytes() {
        return refuse("a header box with a 64-bit size");
    }
    let mut out = b.to_vec();
    let at = 12 + if b.get(8) == Some(&1) { v1 } else { v0 };
    if b[8] == 1 {
        out.get_mut(at..at + 8)
            .ok_or_else(|| InPlace::Refused("a short header box".into()))?
            .copy_from_slice(&duration.to_be_bytes());
    } else {
        let d = u32::try_from(duration)
            .map_err(|_| InPlace::Refused("a duration over 32 bits".into()))?;
        out.get_mut(at..at + 4)
            .ok_or_else(|| InPlace::Refused("a short header box".into()))?
            .copy_from_slice(&d.to_be_bytes());
    }
    Ok(out)
}

fn build_moov(head: &MoovHead<'_>, tracks: &[Samples]) -> Result<Vec<u8>, InPlace> {
    let movie = |t: &TrackHead<'_>, s: &Samples| {
        (u128::from(s.time) * u128::from(head.timescale) + u128::from(t.timescale) / 2)
            / u128::from(t.timescale)
    };
    let mut longest = 0u64;
    for (t, s) in head.tracks.iter().zip(tracks) {
        longest = longest.max(u64::try_from(movie(t, s)).unwrap_or(u64::MAX));
    }
    let mut out =
        Vec::with_capacity(4096 + tracks.iter().map(|s| s.sizes.len() * 6).sum::<usize>());
    let moov = open(&mut out, b"moov");
    // mvhd: duration after creation and modification times and the timescale.
    out.extend_from_slice(&with_duration(head.mvhd, 12, 20, longest)?);
    for (t, s) in head.tracks.iter().zip(tracks) {
        let trak = open(&mut out, b"trak");
        // tkhd: after the times, the track ID and a reserved word.
        let d = u64::try_from(movie(t, s)).unwrap_or(u64::MAX);
        out.extend_from_slice(&with_duration(t.tkhd, 16, 24, d)?);
        let mdia = open(&mut out, b"mdia");
        out.extend_from_slice(&with_duration(t.mdhd, 12, 20, s.time)?);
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
    Ok(out)
}

/// Run-length pairs of `values`.
fn runs<T: Copy + PartialEq>(values: impl IntoIterator<Item = T>) -> Vec<(u32, T)> {
    let mut out: Vec<(u32, T)> = Vec::new();
    for v in values {
        match out.last_mut() {
            Some((n, last)) if *last == v => *n += 1,
            _ => out.push((1, v)),
        }
    }
    out
}

/// `stts`, `ctts`, `stsc`, `stsz`, `stco` or `co64`, and `stss`, in the copy's order.
fn sample_tables(out: &mut Vec<u8>, s: &Samples) -> Result<(), InPlace> {
    let count =
        u32::try_from(s.sizes.len()).map_err(|_| InPlace::Refused("over 2^32 samples".into()))?;
    let stts = runs(s.durations.iter().copied());
    let at = full_box(out, b"stts", 0, 0);
    put32(out, stts.len() as u32);
    for (n, d) in stts {
        put32(out, n);
        put32(out, d);
    }
    close(out, at)?;
    if s.cto.iter().any(|&c| c != 0) {
        let negative = s.cto.iter().any(|&c| c < 0);
        let ctts = runs(s.cto.iter().copied());
        let at = full_box(out, b"ctts", u8::from(negative), 0);
        put32(out, ctts.len() as u32);
        for (n, c) in ctts {
            put32(out, n);
            put32(out, c as u32);
        }
        close(out, at)?;
    }
    let stsc = runs(s.chunks.iter().map(|&(_, n)| n));
    let at = full_box(out, b"stsc", 0, 0);
    put32(out, stsc.len() as u32);
    let mut chunk = 1u32;
    for (chunks, per_chunk) in stsc {
        put32(out, chunk);
        put32(out, per_chunk);
        put32(out, 1);
        chunk += chunks;
    }
    close(out, at)?;
    let at = full_box(out, b"stsz", 0, 0);
    put32(out, 0);
    put32(out, count);
    for &n in &s.sizes {
        put32(out, n);
    }
    close(out, at)?;
    let wide = s.chunks.iter().any(|&(o, _)| o > u64::from(u32::MAX));
    let at = full_box(out, if wide { b"co64" } else { b"stco" }, 0, 0);
    put32(out, s.chunks.len() as u32);
    for &(o, _) in &s.chunks {
        if wide {
            out.extend_from_slice(&o.to_be_bytes());
        } else {
            put32(out, o as u32);
        }
    }
    close(out, at)?;
    if s.sync.contains(&false) {
        let at = full_box(out, b"stss", 0, 0);
        let keys: Vec<u32> = (0..count).filter(|&i| s.sync[i as usize]).collect();
        put32(out, keys.len() as u32);
        for k in keys {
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
    let kids = children(&bytes[moov.header_len()..]).map_err(err)?;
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
    let entries = |kind: &[u8; 4], width: usize| -> Result<Vec<Vec<u64>>, InPlace> {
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
            body: start + 8,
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
        let s = Samples {
            durations: vec![1000; 3],
            sizes: vec![10, 20, 30],
            offsets: vec![100, five_gb, five_gb + 20],
            sync: vec![true, false, true],
            cto: vec![0; 3],
            chunks: vec![(100, 1), (five_gb, 2)],
            time: 3000,
        };
        let mut out = Vec::new();
        sample_tables(&mut out, &s).unwrap();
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
    fn runs_merge_equal_neighbours() {
        assert_eq!(runs([5, 5, 6, 5]), vec![(2, 5), (1, 6), (1, 5)]);
        assert!(runs(Vec::<u32>::new()).is_empty());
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
    fn children_refuse_a_box_past_its_parent() {
        let mut b = Vec::new();
        b.extend_from_slice(&16u32.to_be_bytes());
        b.extend_from_slice(b"free");
        b.extend_from_slice(&[0; 4]);
        assert!(matches!(children(&b), Err(InPlace::Refused(_))));
        b.extend_from_slice(&[0; 4]);
        assert_eq!(children(&b).unwrap().len(), 1);
    }
}
