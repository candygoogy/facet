//! Vertical stitching of packed four-byte pixels, independent of capture and UI.
//!
//! Start with a settled frame. Crop scrollbar tracks before submission. A guide
//! describes one scroll surface with stable part identities. A provider that
//! omits overlays, recycles identities or reports a different instant can make
//! the result ambiguous. Never mix guided and unguided frames in one run.
#![forbid(unsafe_code)]

use std::ops::Range;

/// Unclipped part bounds relative to the frame, in device pixels.
#[derive(Clone, Debug)]
pub struct Part {
    /// Stable across frames.
    pub id: u64,
    /// Horizontal extent.
    pub x: Range<i32>,
    /// Vertical extent.
    pub y: Range<i32>,
    /// Image or animation. Replace only from one complete exposure.
    pub media: bool,
}

/// Scroll coordinates in physical pixels, measured from the top of the surface.
#[derive(Clone, Debug)]
pub struct Guide {
    /// Current position.
    pub position: f64,
    /// Maximum position, excluding viewport height.
    pub extent: f64,
    /// Visible parts, including partially obscured ones.
    pub parts: Vec<Part>,
}

impl Guide {
    /// Invert a provider's percent and view size. Supply the viewport height
    /// used by the provider in its ratio and the conversion from its scroll
    /// units to pixels. A crop's height is generally unsuitable.
    pub fn from_percent(
        percent: f64,
        view: f64,
        viewport: f64,
        scale: f64,
        parts: Vec<Part>,
    ) -> Option<Self> {
        if !(0.0..=100.0).contains(&percent)
            || !(0.0 < view && view < 100.0 && viewport > 0.0 && scale > 0.0)
        {
            return None;
        }
        let extent = viewport * (100.0 / view - 1.0) * scale;
        extent.is_finite().then_some(Self {
            position: extent * (percent / 100.0),
            extent,
            parts,
        })
    }

    fn valid(&self) -> bool {
        self.extent.is_finite()
            && self.extent > 0.0
            && (0.0..=self.extent).contains(&self.position)
            && self.parts.iter().enumerate().all(|(i, p)| {
                !p.x.is_empty() && !p.y.is_empty() && self.parts[..i].iter().all(|q| p.id != q.id)
            })
    }
}

/// A lost or invalid frame can shorten the safe prefix. Always use
/// [`Stitcher::finish`] to obtain the result, even after reaching the limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Accepted at this offset from the first frame, including a refresh in place.
    Accepted(usize),
    /// With a guide, scroll back or retry after settling. Without one, stop.
    Lost,
    /// Size, guidance or layout changed. Start a new run.
    Invalid,
    /// Storage limit reached. The last frame may have been partly consumed.
    Limit,
}

/// A matching plan. Rows above the top cut can contain a header. Rows below
/// the bottom cut belong to the trailing bar of the most recent frame.
struct Band {
    top: usize,
    bottom: usize,
    sides: Vec<(Range<usize>, usize)>,
    media: Vec<Part>,
    // End of the visible page before reserving space for floating pictures.
    media_bottom: usize,
    // Entirely in the overlap, kept from the preceding complete exposure.
    outgoing: Vec<Part>,
    // Media proven stationary since the first exposure, never replacement sources.
    fixed: Vec<Part>,
    // A lower overlay travels with the provisional tail. It is always
    // removed by the next frame, never copied into the permanent prefix.
    trailing: Vec<Part>,
    // Media reported in the previous view that disappeared in the new view,
    // kept in the previous view's coordinates.
    vanished: Vec<Part>,
    entered: Vec<u64>,
    first_footer: bool,
    header: Option<Part>,
    pinned_top: Option<usize>,
    edge: bool,
}

/// An incremental stitcher. Keeps the output itself as its matching history.
pub struct Stitcher {
    width: usize,
    height: usize,
    limit: usize,
    rows: Vec<Box<[u8]>>,
    anchor: Option<Guide>,
    pending: Vec<(u64, usize)>,
    accepted_blank: Vec<u64>,
    allocation_failed: bool,
    joined: bool,
    still: bool,
    disputed: Option<usize>,
    previous: Band,
    provisional_edge: Option<usize>,
}

impl Band {
    fn is_fixed(&self, id: u64) -> bool {
        self.fixed.iter().chain(&self.trailing).any(|p| p.id == id)
    }

    // A picture beside a lower overlay can be fully visible even though
    // some of its rows will be replaced on the next scroll.
    fn complete(&self, p: &Part) -> bool {
        p.y.start >= self.top as i32
            && (p.y.end <= self.bottom as i32
                || (!self.trailing.is_empty()
                    && p.y.end <= self.media_bottom as i32
                    && !self.trailing.iter().any(|q| {
                        p.x.start < q.x.end
                            && q.x.start < p.x.end
                            && p.y.start < q.y.end
                            && q.y.start < p.y.end
                    })))
    }

    fn plain(height: usize) -> Self {
        Self {
            top: 0,
            bottom: height,
            sides: Vec::new(),
            media: Vec::new(),
            media_bottom: height,
            outgoing: Vec::new(),
            fixed: Vec::new(),
            trailing: Vec::new(),
            vanished: Vec::new(),
            entered: Vec::new(),
            first_footer: false,
            header: None,
            pinned_top: None,
            edge: false,
        }
    }
}

impl Stitcher {
    /// Dimensions in device pixels. The height limit includes the first frame.
    pub fn new(width: usize, height: usize, limit: usize) -> Option<Self> {
        if width == 0
            || height == 0
            || height > limit
            || limit > i32::MAX as usize
            || width > i32::MAX as usize
            || width.checked_mul(limit)?.checked_mul(4)? > isize::MAX as usize
        {
            return None;
        }
        Some(Self {
            width,
            height,
            limit,
            rows: Vec::new(),
            anchor: None,
            pending: Vec::new(),
            accepted_blank: Vec::new(),
            allocation_failed: false,
            joined: false,
            still: false,
            disputed: None,
            previous: Band::plain(height),
            provisional_edge: None,
        })
    }

    /// Pending media IDs and their top rows relative to the first frame.
    /// Wait for a complete but blank box, or move just far enough to reveal
    /// its bottom. A nonempty list means the tail is still provisional.
    pub fn pending_media(&self) -> &[(u64, usize)] {
        &self.pending
    }

    /// After the load deadline, keep complete exposures even if still solid.
    /// A box that has never been fully visible cannot be accepted this way.
    pub fn accept_pending(&mut self) {
        let Some(g) = &self.anchor else { return };
        self.pending.retain(|&(id, y)| {
            if g.parts.iter().any(|p| {
                p.id == id && self.previous.complete(p) && y + p.y.len() <= self.rows.len()
            }) {
                self.accepted_blank.push(id);
                false
            } else {
                true
            }
        });
    }

    /// Whether a storage limit was caused by failure to allocate output rows.
    pub fn allocation_failed(&self) -> bool {
        self.allocation_failed
    }

    /// Consume the run. Withhold an unjoined capture and any unresolved media
    /// at the tail. Without bounds, withhold the last viewport unless the
    /// caller supplied an identical settled frame. Each pixel has four bytes.
    pub fn finish(self) -> Vec<Box<[u8]>> {
        self.finish_with_cut().0
    }

    /// Return the verified rows and the number withheld from the joined tail.
    /// An unjoined first frame is handled separately by the caller.
    pub fn finish_with_cut(mut self) -> (Vec<Box<[u8]>>, usize) {
        if !self.joined {
            return (Vec::new(), 0);
        }
        let height = self.rows.len();
        if self.previous.first_footer {
            // The first bar is already in the picture. The last bar hides
            // page pixels we never saw, so report those rows as missing.
            self.rows
                .truncate((height - self.height + self.previous.bottom).max(self.height));
        }
        if self.anchor.is_none() && !self.still {
            self.rows.truncate(self.rows.len() - self.height);
        }
        if let Some(y) = self.provisional_edge {
            self.rows.truncate(y);
        }
        if let Some(y) = self.disputed {
            self.rows.truncate(y);
        }
        if let Some(y) = self.pending.iter().map(|p| p.1).min() {
            self.rows.truncate(y);
        }
        let cut = height - self.rows.len();
        (self.rows, cut)
    }

    // Allocate before touching any existing row, even the provisional footer.
    // On failure the caller can still finish the last accepted picture.
    fn append(&mut self, pixels: &[u8]) -> bool {
        self.append_with(pixels, |source| {
            let mut row = Vec::new();
            row.try_reserve_exact(source.len()).ok()?;
            row.extend_from_slice(source);
            Some(row.into_boxed_slice())
        })
    }

    fn append_with(
        &mut self,
        pixels: &[u8],
        mut allocate: impl FnMut(&[u8]) -> Option<Box<[u8]>>,
    ) -> bool {
        let rows = pixels.chunks_exact(self.width * 4);
        let start = self.rows.len();
        if self.rows.try_reserve(rows.len()).is_err() {
            self.allocation_failed = true;
            return false;
        }
        for source in rows {
            let Some(row) = allocate(source) else {
                self.rows.truncate(start);
                self.allocation_failed = true;
                return false;
            };
            self.rows.push(row);
        }
        true
    }

    /// Offer a packed frame. On a lost match, another frame can still bridge
    /// the gap. If the surface changes, discard further readings from it.
    pub fn push(&mut self, pixels: &[u8], guide: Option<Guide>) -> Step {
        let stride = self.width * 4;
        if pixels.len() != stride * self.height || guide.as_ref().is_some_and(|g| !g.valid()) {
            return Step::Invalid;
        }
        if self.allocation_failed {
            return Step::Limit;
        }
        if self.rows.is_empty() {
            if !self.append(pixels) {
                return Step::Limit;
            }
            self.anchor = guide;
            self.track_media(0);
            return Step::Accepted(0);
        }
        if self.rows.len() == self.limit {
            return Step::Limit;
        }
        let last = self.rows.len() - self.height;
        let (steps, reported) = match (&self.anchor, &guide) {
            (Some(old), Some(new)) => {
                if (old.extent - new.extent).abs() > 0.5 {
                    return Step::Invalid;
                }
                let shift = (new.position - old.position).round();
                if shift < 0. && !self.pending.is_empty() && -shift <= last as f64 {
                    return self.revisit(last - (-shift) as usize, pixels, new);
                }
                if shift < 0.0 || shift > self.height as f64 {
                    return Step::Lost;
                }
                let d = shift as usize;
                if d == 0 {
                    if self.pending.is_empty() {
                        return Step::Lost;
                    }
                    (0..1, None)
                } else {
                    // Allow one device pixel of rounding at either endpoint.
                    (
                        d.saturating_sub(2).max(1)..(d + 3).min(self.height),
                        Some(d),
                    )
                }
            }
            (None, None) => {
                self.still = self.rows[last..]
                    .iter()
                    .map(AsRef::as_ref)
                    .eq(pixels.chunks_exact(stride));
                if self.still {
                    return Step::Lost;
                }
                (1..self.height, None)
            }
            _ => return Step::Invalid,
        };
        let mut found = None;
        let mut conflict = None;
        for d in steps {
            let mut band = if let (Some(a), Some(b)) = (&self.anchor, &guide) {
                let Some(plan) = self.layout(a, b, d) else {
                    continue;
                };
                plan
            } else {
                Band::plain(self.height)
            };
            let mut check = self.compare(last, pixels, &band, d, guide.as_ref());
            if reported == Some(d) && check.is_err() {
                self.verify_edges(last, pixels, &mut band, d);
                check = self.compare(last, pixels, &band, d, guide.as_ref());
            }
            if let Err(row) = check
                && let Some(from) = row.checked_sub(last)
                && self.shadow(last, pixels, &band, d, from)
            {
                band.bottom = from;
                check = self.compare(last, pixels, &band, d, guide.as_ref());
            }
            match check {
                Ok(true) if found.is_some() => return Step::Lost,
                Ok(true) => found = Some((d, band)),
                Err(y) if reported == Some(d) => conflict = Some(y),
                _ => {}
            }
        }
        let Some((d, band)) = found else {
            if let Some(y) = conflict {
                self.dispute(y);
            }
            return Step::Lost;
        };
        if guide.is_none() && d >= self.height.div_ceil(2) {
            return Step::Lost;
        }
        if guide.as_ref().is_some_and(|g| g.parts.is_empty())
            && (1..self.height).any(|other| {
                other != d && self.compare(last, pixels, &band, other, guide.as_ref()) == Ok(true)
            })
        {
            return Step::Lost;
        }
        let off = last + d;
        // The overlap test deliberately ignores moving media. If the top
        // has already disappeared, only an earlier exposure can supply it.
        // The first pair can also reveal a previously unknown footer.
        if let (Some(old), Some(new)) = (&self.anchor, &guide) {
            // The first observation of a bubble can move the cut up.
            // Neither that cut nor a media refresh may split a clipped box.
            if !self.preserves_boxes(old, new, pixels, &band, d) {
                return Step::Lost;
            }
            let missing = new.parts.iter().filter(|p| {
                p.media
                    && !band.is_fixed(p.id)
                    && p.y.start < band.top as i32
                    && !self.span(p).is_empty()
                    && !old.parts.iter().any(|q| {
                        q.media
                            && q.id == p.id
                            && q.x == p.x
                            && q.y.end <= band.bottom as i32
                            && q.y.start.checked_sub(d as i32) == Some(p.y.start)
                            && q.y.end.checked_sub(d as i32) == Some(p.y.end)
                    })
            });
            if let Some(top) = missing.map(|p| p.y.start).min() {
                self.dispute(off.saturating_add_signed(top as isize));
                return Step::Lost;
            }
        }
        // A later short overlap can look perfect just because the disputed
        // row has scrolled out of it. Require that row to be checked again.
        if let Some(y) = self.disputed
            && (y < off + band.top
                || y >= last + band.bottom
                || self.rows[y].as_ref() != &pixels[(y - off) * stride..(y - off + 1) * stride])
        {
            return Step::Lost;
        }
        if self.pending.iter().any(|&(id, y)| {
            !band.is_fixed(id)
                && (y < off + band.top
                    || guide
                        .as_ref()
                        .is_none_or(|g| !g.parts.iter().any(|p| p.id == id && p.media)))
        }) {
            return Step::Lost;
        }
        let end = (off + self.height).min(self.limit);
        // Losing a viewport-height panel can leave only its labels in
        // the report. An unlabelled icon below the overlap would then be
        // appended a second time without contradicting any matched pixel.
        if self.previous.sides.iter().any(|(x, bottom)| {
            *bottom == self.height
                && !band
                    .sides
                    .iter()
                    .any(|(now, b)| now == x && *b == self.height)
        }) {
            return Step::Lost;
        }
        let cut = last + band.bottom;
        // A short step can leave one or both margin samples inside the
        // retained first footer. Use the clear margin just above it instead.
        let margin = if band.first_footer && cut.saturating_sub(2) < self.height {
            band.bottom
        } else {
            cut
        };
        for (x, bottom) in &band.sides {
            if *bottom > band.bottom - d
                && (margin < 2
                    || self.rows[margin - 1][x.clone()] != self.rows[margin - 2][x.clone()])
            {
                return Step::Lost;
            }
        }
        if d > 0
            && self.provisional_edge.is_some()
            && (!band.edge || band.bottom != self.previous.bottom)
        {
            return Step::Lost;
        }
        // A whole moving exposure may neither contain a fixed overlay nor
        // replace its first copy in the output.
        for media in band.media.iter().filter(|p| band.complete(p)) {
            let y = &media.y;
            let x = self.span(media);
            let start = off + y.start as usize;
            let stop = off + y.end as usize;
            if (band.first_footer && start < self.height && stop > band.bottom)
                || band.fixed.iter().any(|p| {
                    let fixed = self.span(p);
                    fixed.start < x.end
                        && x.start < fixed.end
                        && ((p.y.start < y.end && y.start < p.y.end)
                            || ((p.y.start as usize) < stop && start < p.y.end as usize))
                })
            {
                return Step::Lost;
            }
        }
        // Never replace an intact floating image with a partial last view.
        if !band.trailing.is_empty() && end < off + self.height {
            return Step::Limit;
        }
        let old_end = self.rows.len();
        if !self.append(&pixels[(old_end - off) * stride..(end - off) * stride]) {
            return Step::Limit;
        }
        if d > 0 {
            self.provisional_edge = (band.edge
                && (!self.previous.edge || band.bottom != self.previous.bottom))
                .then_some(cut);
        }
        let from = if band.first_footer {
            cut.max(self.height)
        } else {
            cut
        };
        let (prefix, tail) = self.rows.split_at_mut(from);
        for (i, row) in tail.iter_mut().enumerate() {
            let y = from + i;
            let at = (y - off) * stride;
            if y < old_end {
                row.copy_from_slice(&pixels[at..at + stride]);
            }
            for (x, bottom) in &band.sides {
                if y - off < *bottom && (!band.edge || y - off < band.bottom) {
                    row[x.clone()].copy_from_slice(&prefix[margin - 1][x.clone()]);
                }
            }
        }
        for media in band.media.iter().filter(|p| band.complete(p)) {
            let y = &media.y;
            let x = self.span(media);
            if off + y.end as usize <= end {
                for r in y.clone().map(|v| v as usize) {
                    self.rows[off + r][x.clone()]
                        .copy_from_slice(&pixels[r * stride + x.start..r * stride + x.end]);
                }
            }
        }
        if let Some(new) = &guide {
            for q in &band.vanished {
                if let Some(ny) = self.can_replace_vanished(q, new, &band, d, off) {
                    let x = self.span(q);
                    for r in ny {
                        self.rows[off + r][x.clone()]
                            .copy_from_slice(&pixels[r * stride + x.start..r * stride + x.end]);
                    }
                }
            }
        }
        self.anchor = guide;
        self.disputed = None;
        self.previous = band;
        self.track_media(off);
        self.joined |= d > 0;
        if end == self.limit {
            Step::Limit
        } else {
            Step::Accepted(off)
        }
    }

    fn preserves_boxes(
        &self,
        old: &Guide,
        new: &Guide,
        pixels: &[u8],
        band: &Band,
        d: usize,
    ) -> bool {
        let stride = self.width * 4;
        let off = self.rows.len() - self.height + d;
        for p in &new.parts {
            if p.media || p.y.start > 0 || p.y.end <= 0 {
                continue;
            }
            let retained = band.outgoing.iter().any(|a| a.id == p.id);
            // Wider wrappers extend outside the capture and can never
            // supply an entire box. They still undergo normal pixel checks.
            if !retained
                && (p.y.start == 0
                    || p.x.start < 0
                    || p.x.end > self.width as i32
                    || p.y.len() > self.height)
            {
                continue;
            }
            let Some(q) = old.parts.iter().find(|q| q.id == p.id) else {
                continue;
            };
            if !retained
                && (p.y == q.y || (i64::from(q.y.end) - i64::from(p.y.end) - d as i64).abs() > 1)
            {
                continue;
            }
            if (retained && q.y.end >= band.bottom as i32) || p.y.end as usize > band.bottom - d {
                return false;
            }
            let x = self.span(p);
            for m in band.media.iter().filter(|m| band.complete(m)) {
                let mx = self.span(m);
                let shared = mx.start.max(x.start)..mx.end.min(x.end);
                if shared.is_empty() {
                    continue;
                }
                for r in m.y.start as usize..m.y.end.min(p.y.end) as usize {
                    if self.rows[off + r][shared.clone()]
                        != pixels[r * stride + shared.start..r * stride + shared.end]
                    {
                        return false;
                    }
                }
            }
        }
        true
    }

    // Only extend the tail over a connected, stationary shadow on a
    // flat background. Every newly revealed pixel must match that
    // background. Everything beside the shadow must scroll exactly.
    fn shadow(&self, last: usize, pixels: &[u8], band: &Band, d: usize, from: usize) -> bool {
        let Some(p) = band
            .trailing
            .iter()
            .find(|p| p.y.start as usize == band.bottom)
        else {
            return false;
        };
        if d == 0
            || from <= d + band.top
            || band.bottom - from > p.y.len()
            || band.fixed.iter().any(|q| q.y.end as usize > from - d)
        {
            return false;
        }
        let stride = self.width * 4;
        let row = |r: usize| &pixels[r * stride..(r + 1) * stride];
        let image = self.span(p);
        let pad = p.y.len() * 4;
        let area = image.start.saturating_sub(pad)..(image.end + pad).min(stride);
        let above = &self.rows[last + from - 1][area.clone()];
        let bg = &above[..4];
        if !above.as_chunks::<4>().0.iter().all(|px| px == bg) {
            return false;
        }
        let mut attached = image;
        for r in (from..band.bottom).rev() {
            let old = &self.rows[last + r];
            let scroll = row(r - d);
            if old[..area.start] != scroll[..area.start]
                || old[area.end..] != scroll[area.end..]
                || old[area.clone()] != row(r)[area.clone()]
                || (r - d < from
                    && !scroll[area.clone()]
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .all(|px| px == bg))
            {
                return false;
            }
            let mut ink = old[area.clone()].as_chunks::<4>().0.iter();
            let Some(first) = ink.position(|px| px != bg) else {
                return false;
            };
            let left = area.start + first * 4;
            let right = left + 4 + ink.by_ref().take_while(|px| *px != bg).count() * 4;
            if left >= attached.end || attached.start >= right || ink.any(|px| px != bg) {
                return false;
            }
            attached = left..right;
        }
        true
    }

    // Try only the exact reported displacement, and only after the regular
    // comparison failed. Overlays can explain disagreement in the overlap.
    // They never supply pixels for the newly appended page content.
    fn verify_edges(&self, last: usize, pixels: &[u8], band: &mut Band, d: usize) {
        let stride = self.width * 4;
        let h = self.height;
        let row = |r: usize| &pixels[r * stride..(r + 1) * stride];
        // A stationary band must disagree at the scrolling position on
        // every row. Never mask a flat or repeating match. Remember only
        // the location of the first copy, and prove it again on each move.
        let overlap = h - d;
        if band.top == 0 && band.media.is_empty() && band.sides.is_empty() {
            let from = self.previous.pinned_top.unwrap_or(last);
            let top = (0..overlap)
                .take_while(|&r| {
                    self.rows[from + r].as_ref() == row(r)
                        && self.rows[last + r + d].as_ref() != row(r)
                })
                .count();
            if top <= h / 2 && (1..top).any(|r| row(r) != row(0)) {
                band.top = top;
                band.pinned_top = Some(from);
            }
        }
        if band.bottom == h {
            let bottom = (d..h)
                .rev()
                .take_while(|&r| {
                    let old = self.rows[last + r].as_ref();
                    old == row(r) && old != row(r - d)
                })
                .count();
            let detailed = (h - bottom..h).any(|r| row(r) != row(h - 1));
            // A one-pixel window edge has no vertical detail. Require
            // horizontal detail and a disagreement in every column.
            let tail = row(h - 1).as_chunks::<4>().0;
            let line = bottom == 1
                && tail.iter().any(|p| p != &tail[0])
                && tail
                    .iter()
                    .zip(row(h - d - 1).as_chunks::<4>().0)
                    .all(|(a, b)| a != b);
            if line
                || (bottom <= h / 2 && detailed && band.media.is_empty() && band.sides.is_empty())
            {
                band.bottom -= bottom;
                band.edge = true;
            }
        }

        // A rounded side bound may miss one column. Require the exact same
        // stationary column in the first exposure, and never extend the
        // rectangle into the rows we will append.
        for (x, bottom) in &mut band.sides {
            if *bottom > band.bottom.saturating_sub(d) || *bottom <= band.top {
                continue;
            }
            let fixed = |col: usize| {
                (band.top..*bottom).all(|y| self.rows[y][col..col + 4] == row(y)[col..col + 4])
            };
            if x.start >= 4 && fixed(x.start - 4) {
                x.start -= 4;
            }
            if x.end < stride && fixed(x.end) {
                x.end += 4;
            }
        }

        // A provider may keep reporting a pinned row in document coordinates.
        // Match the entire interior of a reported row from the first view.
        // The two border rows and everything outside it must still scroll.
        if band.top != 0 || !band.media.is_empty() || !band.sides.is_empty() {
            return;
        }
        let matches = |p: &Part| {
            let x = self.span(p);
            if p.media
                || p.y.start < 0
                || p.y.end > h as i32
                || p.y.len() < 4
                || p.y.len() >= band.bottom.saturating_sub(d)
                || x.len() <= stride / 2
            {
                return false;
            }
            let mut detail = false;
            for y in 1..p.y.len() - 1 {
                let src = &self.rows[p.y.start as usize + y][x.clone()];
                if src != &row(y)[x.clone()] {
                    return false;
                }
                detail |= src != &row(1)[x.clone()];
            }
            detail
        };
        let source = if let Some(p) = &self.previous.header {
            matches(p).then_some(p)
        } else if last == 0 {
            self.anchor
                .as_ref()
                .and_then(|g| g.parts.iter().find(|p| p.y.end <= d as i32 && matches(p)))
        } else {
            None
        };
        if let Some(p) = source {
            band.header = Some(p.clone());
        }
    }

    /// Compare bracketed samples taken at one unchanged report. A pinned
    /// header can reflect a playing video through translucent paint. Only
    /// ignore that motion where the layout would keep the earlier rows.
    /// This does not accept a join: push still verifies the entire overlap.
    pub fn same_content(&self, a: &[u8], b: &[u8], g: &Guide) -> bool {
        let stride = self.width * 4;
        if a.len() != stride * self.height || b.len() != a.len() {
            return false;
        }
        if a == b {
            return true;
        }
        let mut masks = Vec::new();
        for p in &g.parts {
            if p.media {
                masks.push(p);
            }
        }
        if let Some(old) = &self.anchor {
            let shift = (g.position - old.position).round();
            if (0.0..self.height as f64).contains(&shift)
                && let Some(band) = self.layout(old, g, shift as usize)
            {
                masks.extend(g.parts.iter().filter(|p| {
                    !p.media
                        && p.y.start <= 0
                        && p.y.end <= band.top as i32
                        && old
                            .parts
                            .iter()
                            .any(|q| q.id == p.id && q.x == p.x && q.y == p.y)
                }));
            }
        }
        let mut spans = Vec::new();
        for (y, (left, right)) in a
            .chunks_exact(stride)
            .zip(b.chunks_exact(stride))
            .enumerate()
        {
            if left == right {
                continue;
            }
            let mut start = 0;
            spans.clear();
            spans.extend(
                masks
                    .iter()
                    .filter(|p| p.y.contains(&(y as i32)))
                    .map(|p| self.span(p)),
            );
            spans.sort_unstable_by_key(|s| s.start);
            for span in spans.iter().cloned().chain(std::iter::once(stride..stride)) {
                if start < span.start && left[start..span.start] != right[start..span.start] {
                    return false;
                }
                start = start.max(span.end);
            }
        }
        true
    }

    fn dispute(&mut self, y: usize) {
        self.disputed = Some(self.disputed.map_or(y, |old| old.min(y)));
    }

    fn track_media(&mut self, off: usize) {
        self.pending.clear();
        let Some(g) = &self.anchor else { return };
        self.accepted_blank
            .retain(|id| g.parts.iter().any(|p| p.id == *id && p.media));
        for p in &g.parts {
            if !p.media || self.previous.is_fixed(p.id) || p.y.start < self.previous.top as i32 {
                continue;
            }
            let y = off + p.y.start as usize;
            let end = off + p.y.end as usize;
            let x = self.span(p);
            if x.is_empty() {
                continue;
            }
            // A featureless centre can be a loading placeholder. Do not let it
            // scroll out of reach, even when the frame pair agrees perfectly.
            if !self.previous.complete(p)
                || end > self.rows.len()
                || (!self.accepted_blank.contains(&p.id) && self.blank(y..end, x))
            {
                self.pending.push((p.id, y));
            }
        }
    }

    fn blank(&self, y: Range<usize>, x: Range<usize>) -> bool {
        let dx = x.len() / 32 * 4;
        let dy = y.len() / 8;
        let first = &self.rows[y.start + dy][x.start + dx..x.start + dx + 4];
        self.rows[y.start + dy..y.end - dy].iter().all(|row| {
            row[x.start + dx..x.end - dx]
                .as_chunks::<4>()
                .0
                .iter()
                .all(|px| px == first)
        })
    }

    // A short backtrack can expose a loaded image that was still blank at
    // the frontier. Require identical page coordinates and unchanged pixels
    // on both sides of the replacement. Never move the frontier backwards.
    fn revisit(&mut self, off: usize, pixels: &[u8], new: &Guide) -> Step {
        let stride = self.width * 4;
        let Some(anchor) = &self.anchor else {
            return Step::Lost;
        };
        let Some(band) = self.layout(anchor, new, 0) else {
            return Step::Lost;
        };
        if !band.fixed.is_empty()
            || !band.trailing.is_empty()
            || self.compare(off, pixels, &band, 0, Some(new)) != Ok(true)
        {
            return Step::Lost;
        }
        let mut changed = false;
        for &(id, y) in &self.pending {
            let Some(p) = new.parts.iter().find(|p| p.id == id && p.media) else {
                continue;
            };
            let Some(q) = self
                .anchor
                .as_ref()
                .and_then(|g| g.parts.iter().find(|q| q.id == id))
            else {
                continue;
            };
            let x = self.span(p);
            if p.x != q.x
                || p.y.len() != q.y.len()
                || p.y.start <= self.previous.top as i32
                || p.y.end >= self.previous.bottom as i32
                || off + p.y.start as usize != y
            {
                continue;
            }
            let end = off + p.y.end as usize;
            let source = &pixels[(y - off) * stride..(end - off) * stride];
            for (row, frame_row) in self.rows[y..end]
                .iter_mut()
                .zip(source.chunks_exact(stride))
            {
                row[x.clone()].copy_from_slice(&frame_row[x.clone()]);
            }
            changed = true;
        }
        if changed {
            self.track_media(self.rows.len() - self.height);
            Step::Accepted(off)
        } else {
            Step::Lost
        }
    }

    fn span(&self, p: &Part) -> Range<usize> {
        let clip = |v: i32| v.clamp(0, self.width as i32) as usize * 4;
        clip(p.x.start)..clip(p.x.end)
    }

    fn layout(&self, old: &Guide, new: &Guide, d: usize) -> Option<Band> {
        let mut band = Band::plain(self.height);
        if d == 0 {
            band.entered.clone_from(&self.previous.entered);
            band.outgoing.clone_from(&self.previous.outgoing);
            band.header.clone_from(&self.previous.header);
            band.pinned_top = self.previous.pinned_top;
            band.edge = self.previous.edge;
            band.top = self.previous.top;
            band.bottom = self.previous.bottom;
            band.media_bottom = self.previous.media_bottom;
            band.sides.clone_from(&self.previous.sides);
        }
        let previous = |p: &Part| old.parts.iter().find(|q| q.id == p.id);
        let moves = |p: &Part, q: &Part| {
            (i64::from(q.y.start) - i64::from(p.y.start) - d as i64).abs() <= 1
        };
        for p in &new.parts {
            let span = self.span(p);
            if span.is_empty() {
                continue;
            }
            if p.media {
                if let Some(q) = previous(p) {
                    if !q.media || q.x != p.x {
                        return None;
                    }
                    if self.previous.is_fixed(p.id) || (d != 0 && p.y == q.y) {
                        if p.y != q.y || p.y.start < 0 || p.y.end > self.height as i32 {
                            return None;
                        }
                        // A late stationary image can only have arrived in
                        // the last strip. Never reclassify a moving image.
                        if self.joined
                            && !self.previous.is_fixed(p.id)
                            && !self.previous.entered.contains(&p.id)
                        {
                            return None;
                        }
                        band.fixed.push(p.clone());
                        continue;
                    }
                    let shift = if d == 0 {
                        (new.position - old.position).round() as i64
                    } else {
                        d as i64
                    };
                    if i64::from(q.y.start) - i64::from(p.y.start) != shift
                        || i64::from(q.y.end) - i64::from(p.y.end) != shift
                    {
                        return None;
                    }
                } else if old.parts.iter().any(|q| {
                    q.media && q.x == p.x && q.y == p.y && !new.parts.iter().any(|r| r.id == q.id)
                }) {
                    // A different identity in the exact same box could be a
                    // recreated overlay. Replacing the overlap would duplicate it.
                    return None;
                }
                if previous(p).is_none()
                    && p.y.start >= (self.height - d) as i32
                    && p.y.end <= self.height as i32
                {
                    band.entered.push(p.id);
                }
                band.media.push(p.clone());
                continue;
            }
            let Some(q) = previous(p) else { continue };
            if p.x != q.x {
                return None;
            }
            // Clipping a moving box can repaint its own controls. Keep the
            // complete earlier box, including its scrollbar. Its bottom must
            // move with the page even when the reported top is clipped to 0.
            // Neither the bottom edge nor any new row may be masked.
            if d > 0
                && !q.media
                && p.y.start <= 0
                && p.y.end > 0
                && (p.y.start == 0 || moves(p, q))
                && (i64::from(q.y.end) - i64::from(p.y.end) - d as i64).abs() <= 1
                && ((q.y.start > self.previous.top as i32 && q.y.start < d as i32)
                    || self.previous.outgoing.iter().any(|a| a.id == p.id))
                && q.y.end < self.previous.bottom as i32
            {
                band.outgoing.push(p.clone());
                continue;
            }
            if moves(p, q) && p.y != q.y {
                continue;
            }
            if d == 0 {
                continue;
            }
            let bottom = p.y.end.clamp(0, self.height as i32) as usize;
            let top = p.y.start.clamp(0, self.height as i32) as usize;
            let separate = new
                .parts
                .iter()
                .any(|r| previous(r).is_some_and(|s| moves(r, s)))
                && !new.parts.iter().any(|r| {
                    p.x.start < r.x.end
                        && r.x.start < p.x.end
                        && previous(r).is_some_and(|s| moves(r, s) && r.y != s.y)
                });
            if separate && span.len() < self.width * 2 {
                // Like the adapter's full-height panel, a panel below
                // a header can end one rounded pixel beyond the crop.
                if q.y.end > self.height as i32
                    && (q.y.end as usize != self.height + 1 || q.y != p.y)
                {
                    return None;
                }
                band.sides.push((span, bottom));
            } else if bottom <= self.height / 2 {
                band.top = band.top.max(bottom);
            } else if top >= self.height / 2 && p.y == q.y {
                // A floating control's shadow can extend beyond its bounds.
                let margin = if bottom == self.height {
                    0
                } else {
                    bottom - top
                };
                band.bottom = band.bottom.min(top.saturating_sub(margin));
            } else {
                return None;
            }
        }
        if self
            .previous
            .fixed
            .iter()
            .chain(&self.previous.trailing)
            .any(|p| !band.is_fixed(p.id))
        {
            return None;
        }
        band.first_footer = if d == 0 {
            self.previous.first_footer
        } else {
            band.fixed.iter().any(|p| p.y.start >= band.bottom as i32)
        };
        // Keep the first copy of a reported footer. Otherwise start the
        // replaceable tail above the lower images. Even a one-row move
        // then replaces each old image in full, using only the new view.
        if !band.first_footer {
            band.trailing.extend(
                band.fixed
                    .extract_if(.., |p| p.y.start as usize >= self.height / 2),
            );
            if d != 0 {
                band.media_bottom = band.bottom;
            }
            for p in &band.trailing {
                let x = self.span(p);
                if band.sides.iter().any(|(side, bottom)| {
                    *bottom > p.y.start as usize && side.start < x.end && x.start < side.end
                }) {
                    return None;
                }
                band.bottom = band.bottom.min(p.y.start as usize);
            }
        }
        for p in &band.fixed {
            if (self.joined && !self.previous.is_fixed(p.id))
                || (p.y.start < band.bottom as i32
                    && p.y.end as usize > band.bottom.saturating_sub(d))
            {
                return None;
            }
        }
        if self.joined
            && (band.first_footer != self.previous.first_footer
                || (band.first_footer && band.bottom != self.previous.bottom))
        {
            return None;
        }
        if d > 0 || (new.position - old.position).round() == 0.0 {
            for q in &old.parts {
                if q.media
                    && !self.previous.is_fixed(q.id)
                    && q.y.end > 0
                    && q.y.start < self.height as i32
                    && !self.span(q).is_empty()
                    && !new.parts.iter().any(|p| p.id == q.id)
                {
                    band.vanished.push(q.clone());
                }
            }
        }
        Some(band)
    }

    // A one-view picture that vanished may be overwritten whole from the new
    // view only when the shifted box lies cleanly inside the usable page area
    // and touches no fixed overlay, clipped box or incomplete media.
    fn can_replace_vanished(
        &self,
        q: &Part,
        new: &Guide,
        band: &Band,
        d: usize,
        off: usize,
    ) -> Option<Range<usize>> {
        if q.y.start < self.previous.top as i32 || q.y.end > self.height as i32 {
            return None;
        }
        let ny_start = i64::from(q.y.start) - d as i64;
        let ny_end = i64::from(q.y.end) - d as i64;
        if ny_start < band.top as i64 || ny_end > band.bottom as i64 {
            return None;
        }
        let ny = ny_start as usize..ny_end as usize;
        let start = off + ny.start;
        let stop = off + ny.end;
        let end = (off + self.height).min(self.limit);
        if stop > end || (band.first_footer && start < self.height && stop > band.bottom) {
            return None;
        }
        let x = self.span(q);
        let overlaps = |px: Range<usize>, py: Range<i32>| {
            px.start < x.end
                && x.start < px.end
                && py.start < ny.end as i32
                && (ny.start as i32) < py.end
        };
        if band.fixed.iter().any(|p| {
            let fx = self.span(p);
            fx.start < x.end
                && x.start < fx.end
                && ((p.y.start < ny.end as i32 && (ny.start as i32) < p.y.end)
                    || ((p.y.start as usize) < stop && start < p.y.end as usize))
        }) {
            return None;
        }
        if band
            .trailing
            .iter()
            .any(|p| overlaps(self.span(p), p.y.clone()))
        {
            return None;
        }
        if band
            .sides
            .iter()
            .any(|(sx, bottom)| sx.start < x.end && x.start < sx.end && ny.start < *bottom)
        {
            return None;
        }
        if let Some(p) = &band.header {
            let hx = self.span(p);
            if hx.start < x.end && x.start < hx.end && ny.start + 1 < p.y.len() && 1 < ny.end {
                return None;
            }
        }
        if band.outgoing.iter().any(|p| {
            let ox = self.span(p);
            ox.start < x.end && x.start < ox.end && ny.start < p.y.end as usize
        }) {
            return None;
        }
        if new.parts.iter().any(|p| {
            !p.media
                && p.y.start < 0
                && p.y.end > 0
                && p.x.start >= 0
                && p.x.end <= self.width as i32
                && p.y.len() <= self.height
                && overlaps(self.span(p), p.y.clone())
        }) {
            return None;
        }
        if band
            .media
            .iter()
            .any(|m| !band.complete(m) && overlaps(self.span(m), m.y.clone()))
        {
            return None;
        }
        Some(ny)
    }

    // Ok(false) means the overlap has no usable vertical detail. Err carries
    // the first contradictory output row, including a one-pixel difference.
    fn compare(
        &self,
        start_row: usize,
        pixels: &[u8],
        band: &Band,
        d: usize,
        guide: Option<&Guide>,
    ) -> Result<bool, usize> {
        let stride = self.width * 4;
        let old = &self.rows[start_row..];
        // Layout is only a hypothesis. Confirm each fixed image against the
        // original pixels, including those outside the candidate overlap.
        let first = band.fixed.iter().map(|p| (p, 0));
        let last = band.trailing.iter().map(|p| (p, start_row));
        for (p, from) in first.chain(last) {
            let x = self.span(p);
            for y in p.y.clone().map(|y| y as usize) {
                if self.rows[from + y][x.clone()]
                    != pixels[y * stride + x.start..y * stride + x.end]
                {
                    return Ok(false);
                }
            }
        }
        if band.first_footer
            && self.rows[band.bottom..self.height]
                .iter()
                .map(AsRef::as_ref)
                .ne(pixels[band.bottom * stride..].chunks_exact(stride))
        {
            return Ok(false);
        }
        let end = band.bottom.saturating_sub(d);
        let mut replace_vanished = Vec::new();
        let mut check_vanished = Vec::new();
        if !band.vanished.is_empty() {
            let off = start_row + d;
            for q in &band.vanished {
                if let Some(new) = guide
                    && let Some(ny) = self.can_replace_vanished(q, new, band, d, off)
                {
                    replace_vanished.push((self.span(q), ny));
                } else {
                    let ny_start = i64::from(q.y.start) - d as i64;
                    let ny_end = i64::from(q.y.end) - d as i64;
                    if ny_end > band.top as i64 && ny_start < end as i64 {
                        let q_top = start_row.saturating_add_signed(q.y.start as isize);
                        check_vanished.push((self.span(q), ny_start, ny_end, q_top));
                    }
                }
            }
        }
        let mut detail = false;
        let mut skip = Vec::new();
        let mut soft = Vec::new();
        for r in band.top..end {
            let output = start_row + r + d;
            if band.first_footer && (band.bottom..self.height).contains(&output) {
                continue;
            }
            let a = &old[r + d];
            let b = &pixels[r * stride..(r + 1) * stride];
            skip.clear();
            for p in &band.fixed {
                if p.y.contains(&(r as i32)) || p.y.contains(&(output as i32)) {
                    skip.push(self.span(p));
                }
            }
            if let Some(p) = &band.header
                && (1..p.y.len() - 1).contains(&r)
            {
                skip.push(self.span(p));
            }
            skip.extend(
                band.sides
                    .iter()
                    .filter(|(_, bottom)| r < *bottom)
                    .map(|(x, _)| x.clone()),
            );
            for (vx, ny) in &replace_vanished {
                if ny.contains(&r) {
                    skip.push(vx.clone());
                }
            }
            let has_check = check_vanished
                .iter()
                .any(|(_, s, e, _)| *s <= r as i64 && (r as i64) < *e);
            if !has_check {
                for p in &band.outgoing {
                    if r + 1 < p.y.end as usize {
                        skip.push(self.span(p));
                    }
                }
                skip.extend(
                    band.media
                        .iter()
                        .filter(|p| p.y.contains(&(r as i32)))
                        .map(|p| self.span(p)),
                );
            } else {
                // Non-replacing masks (clipped boxes and top-clipped media that
                // will never become pending) must not hide a vanished picture.
                skip.extend(
                    band.media
                        .iter()
                        .filter(|p| p.y.start >= band.top as i32 && p.y.contains(&(r as i32)))
                        .map(|p| self.span(p)),
                );
                soft.clear();
                for p in &band.outgoing {
                    if r + 1 < p.y.end as usize {
                        soft.push(self.span(p));
                    }
                }
                soft.extend(
                    band.media
                        .iter()
                        .filter(|p| p.y.start < band.top as i32 && p.y.contains(&(r as i32)))
                        .map(|p| self.span(p)),
                );
                for (vx, ny_start, ny_end, _) in &check_vanished {
                    if *ny_start <= r as i64 && (r as i64) < *ny_end {
                        let mut i = 0;
                        while i < soft.len() {
                            let s = soft[i].clone();
                            if s.end <= vx.start || vx.end <= s.start {
                                i += 1;
                            } else {
                                soft.swap_remove(i);
                                if s.start < vx.start {
                                    soft.push(s.start..vx.start);
                                }
                                if vx.end < s.end {
                                    soft.push(vx.end..s.end);
                                }
                            }
                        }
                    }
                }
                skip.append(&mut soft);
            }
            skip.sort_unstable_by_key(|x| x.start);
            let mut start = 0;
            for x in skip.iter().cloned().chain(std::iter::once(stride..stride)) {
                if start < x.start {
                    let s = start..x.start;
                    if a[s.clone()] != b[s.clone()] {
                        let mut err = start_row + r + d;
                        if has_check {
                            for (vx, ny_start, ny_end, q_top) in &check_vanished {
                                if *ny_start <= r as i64 && (r as i64) < *ny_end {
                                    let overlap = s.start.max(vx.start)..s.end.min(vx.end);
                                    if !overlap.is_empty() && a[overlap.clone()] != b[overlap] {
                                        err = err.min(*q_top);
                                    }
                                }
                            }
                        }
                        return Err(err);
                    }
                    if !detail
                        && r > band.top
                        && a[s.clone()] != old[r + d - 1][s.clone()]
                        && (d == 0 || a[s.clone()] != old[r][s])
                    {
                        detail = true;
                    }
                }
                start = start.max(x.end);
            }
        }
        Ok(detail)
    }
}

#[cfg(test)]
mod tests;
