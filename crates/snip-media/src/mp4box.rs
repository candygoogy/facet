//! A small reader for MP4 (ISO BMFF) boxes held in memory: a box's children, big-endian
//! fields, the timescale of an `mvhd` or `mdhd`. Shared by the in-place finish
//! ([`crate::finish`]) and the trim's keyframe check ([`crate::trim`]); anything that does
//! not fit the layout is [`Malformed`], never a panic.

/// Why a box could not be read: the message says which box or field.
#[derive(Debug)]
pub(crate) struct Malformed(pub(crate) String);

pub(crate) fn malformed<T>(why: impl Into<String>) -> Result<T, Malformed> {
    Err(Malformed(why.into()))
}

/// A box inside another: its type, whole bytes and contents.
pub(crate) struct Child<'a> {
    pub(crate) kind: [u8; 4],
    pub(crate) whole: &'a [u8],
    pub(crate) body: &'a [u8],
}

/// Visits every child box that makes up `b` (a box's contents), which they must fill exactly.
pub(crate) fn for_each_child<'a, E: From<Malformed>>(
    b: &'a [u8],
    mut visit: impl FnMut(Child<'a>) -> Result<(), E>,
) -> Result<(), E> {
    let mut at = 0usize;
    while at < b.len() {
        let mut r = Reader::new(&b[at..]);
        let size = r.u32()?;
        let kind = r.kind()?;
        let (size, header) = match size {
            0 => return Err(Malformed("a box that runs to the end of its parent".into()).into()),
            1 => (usize::try_from(r.u64()?).unwrap_or(usize::MAX), 16),
            s => (s as usize, 8),
        };
        if size < header || size > b.len() - at {
            return Err(Malformed(format!(
                "a {} box past the end of its parent",
                String::from_utf8_lossy(&kind)
            ))
            .into());
        }
        visit(Child {
            kind,
            whole: &b[at..at + size],
            body: &b[at + header..at + size],
        })?;
        at += size;
    }
    Ok(())
}

/// The boxes that make up `b` (a box's contents), which they must fill exactly.
pub(crate) fn children(b: &[u8]) -> Result<Vec<Child<'_>>, Malformed> {
    let mut out = Vec::new();
    for_each_child(b, |c| -> Result<(), Malformed> {
        out.push(c);
        Ok(())
    })?;
    Ok(out)
}

/// The whole bytes of the only child of `kind` in `kids`.
pub(crate) fn only<'a>(kids: &[Child<'a>], kind: &[u8; 4]) -> Result<&'a [u8], Malformed> {
    let mut found = kids.iter().filter(|c| c.kind == *kind);
    match (found.next(), found.next()) {
        (Some(c), None) => Ok(c.whole),
        _ => malformed(format!(
            "not exactly one {} box",
            String::from_utf8_lossy(kind)
        )),
    }
}

/// The contents of the first child of `kind` in `kids`, if any.
pub(crate) fn first<'a>(kids: &[Child<'a>], kind: &[u8; 4]) -> Option<&'a [u8]> {
    kids.iter().find(|c| c.kind == *kind).map(|c| c.body)
}

/// The timescale of an `mvhd` or `mdhd` body: at `v0` bytes in for version 0, `v1` for 1.
pub(crate) fn header_timescale(body: &[u8], v0: usize, v1: usize) -> Result<u32, Malformed> {
    let mut r = Reader::new(body);
    let (version, _) = r.full()?;
    let at = match version {
        0 => v0,
        1 => v1,
        _ => return malformed("an unknown header version"),
    };
    let mut r = Reader::new(body);
    r.take(at)?;
    let ts = r.u32()?;
    if ts == 0 {
        return malformed("a zero timescale");
    }
    Ok(ts)
}

/// Big-endian reads from a slice; running off its end is [`Malformed`].
pub(crate) struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(b: &'a [u8]) -> Reader<'a> {
        Reader { b, at: 0 }
    }

    pub(crate) fn take(&mut self, n: usize) -> Result<&'a [u8], Malformed> {
        let s = self
            .b
            .get(self.at..self.at.saturating_add(n))
            .ok_or_else(|| Malformed("a box shorter than its fields".into()))?;
        self.at += n;
        Ok(s)
    }

    pub(crate) fn u8(&mut self) -> Result<u8, Malformed> {
        Ok(self.take(1)?[0])
    }

    pub(crate) fn u32(&mut self) -> Result<u32, Malformed> {
        let s = self.take(4)?;
        Ok(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
    }

    pub(crate) fn u64(&mut self) -> Result<u64, Malformed> {
        let s = self.take(8)?;
        Ok(u64::from_be_bytes([
            s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
        ]))
    }

    pub(crate) fn kind(&mut self) -> Result<[u8; 4], Malformed> {
        let s = self.take(4)?;
        Ok([s[0], s[1], s[2], s[3]])
    }

    /// Version and flags of a full box.
    pub(crate) fn full(&mut self) -> Result<(u8, u32), Malformed> {
        let v = self.u32()?;
        Ok(((v >> 24) as u8, v & 0x00ff_ffff))
    }

    /// Bytes left to read.
    pub(crate) fn rest(&self) -> usize {
        self.b.len() - self.at
    }
}
