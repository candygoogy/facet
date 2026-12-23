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
    media: Vec<(Range<usize>, Range<i32>)>,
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
    joined: bool,
    still: bool,
    disputed: Option<usize>,
    previous: Band,
    provisional_edge: Option<usize>,
}

impl Band {
    fn plain(height: usize) -> Self {
        Self {
            top: 0,
            bottom: height,
            sides: Vec::new(),
            media: Vec::new(),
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

    /// Consume the run. Withhold an unjoined capture and any unresolved media
    /// at the tail. Without bounds, withhold the last viewport unless the
    /// caller supplied an identical settled frame. Each pixel has four bytes.
    pub fn finish(mut self) -> Vec<Box<[u8]>> {
        if !self.joined {
            return Vec::new();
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
        self.rows
    }

    /// Offer a packed frame. On a lost match, another frame can still bridge
    /// the gap. If the surface changes, discard further readings from it.
    pub fn push(&mut self, pixels: &[u8], guide: Option<Guide>) -> Step {
        let stride = self.width * 4;
        if pixels.len() != stride * self.height || guide.as_ref().is_some_and(|g| !g.valid()) {
            return Step::Invalid;
        }
        if self.rows.is_empty() {
            self.rows.extend(pixels.chunks_exact(stride).map(Box::from));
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
                    // Growth can reveal an image that was an unreported
                    // placeholder. Its new position cannot locate the old
                    // pixels, so withhold the last unverified viewport.
                    if new
                        .parts
                        .iter()
                        .any(|p| p.media && !old.parts.iter().any(|q| q.media && q.id == p.id))
                    {
                        self.dispute(last);
                    }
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
            let mut check = self.compare(last, pixels, &band, d);
            if reported == Some(d) && check.is_err() {
                self.verify_edges(last, pixels, &mut band, d);
                check = self.compare(last, pixels, &band, d);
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
            && (1..self.height)
                .any(|other| other != d && self.compare(last, pixels, &band, other) == Ok(true))
        {
            return Step::Lost;
        }
        let off = last + d;
        // The overlap test deliberately ignores moving media. If the top
        // has already disappeared, only an earlier exposure can supply it.
        // The first pair can also reveal a previously unknown footer.
        if let (Some(old), Some(new)) = (&self.anchor, &guide) {
            let missing = new.parts.iter().filter(|p| {
                p.media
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
            y < off + band.top
                || guide
                    .as_ref()
                    .is_none_or(|g| !g.parts.iter().any(|p| p.id == id && p.media))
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
        for (x, bottom) in &band.sides {
            if *bottom > band.bottom - d
                && (cut < 2 || self.rows[cut - 1][x.clone()] != self.rows[cut - 2][x.clone()])
            {
                return Step::Lost;
            }
        }
        if d > 0 {
            // A single repeated last row can be coincidence. Require the
            // same edge on a second real move before publishing the repair.
            if self.provisional_edge.is_some()
                && (!band.edge || band.bottom != self.previous.bottom)
            {
                return Step::Lost;
            }
            self.provisional_edge = (band.edge
                && (!self.previous.edge || band.bottom != self.previous.bottom))
                .then_some(cut);
        }
        self.rows.truncate(cut);
        for y in cut..end {
            let at = (y - off) * stride;
            let mut row = Box::<[u8]>::from(&pixels[at..at + stride]);
            for (x, bottom) in &band.sides {
                if y - off < *bottom && (!band.edge || y - off < band.bottom) {
                    row[x.clone()].copy_from_slice(&self.rows[cut - 1][x.clone()]);
                }
            }
            self.rows.push(row);
        }
        for (x, y) in &band.media {
            if y.start >= band.top as i32
                && y.end <= band.bottom as i32
                && off + y.end as usize <= end
            {
                for r in y.clone().map(|v| v as usize) {
                    self.rows[off + r][x.clone()]
                        .copy_from_slice(&pixels[r * stride + x.start..r * stride + x.end]);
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
        for p in &g.parts {
            if !p.media || p.y.start < self.previous.top as i32 {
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
            if end > off + self.previous.bottom || end > self.rows.len() || self.blank(y..end, x) {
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
        if self.compare(off, pixels, &band, 0) != Ok(true) {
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
            band.header.clone_from(&self.previous.header);
            band.pinned_top = self.previous.pinned_top;
            band.edge = self.previous.edge;
            band.top = self.previous.top;
            band.bottom = self.previous.bottom;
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
                band.media.push((span, p.y.clone()));
                continue;
            }
            let Some(q) = previous(p) else { continue };
            if p.x != q.x {
                return None;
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
                if q.y.end > self.height as i32 {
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
        Some(band)
    }

    // Ok(false) means the overlap has no usable vertical detail. Err carries
    // the first contradictory output row, including a one-pixel difference.
    fn compare(
        &self,
        start_row: usize,
        pixels: &[u8],
        band: &Band,
        d: usize,
    ) -> Result<bool, usize> {
        let stride = self.width * 4;
        let old = &self.rows[start_row..];
        let mut detail = false;
        let mut skip = Vec::new();
        let end = band.bottom.saturating_sub(d);
        for r in band.top..end {
            let a = &old[r + d];
            let b = &pixels[r * stride..(r + 1) * stride];
            skip.clear();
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
            skip.extend(
                band.media
                    .iter()
                    .filter(|(_, y)| y.contains(&(r as i32)))
                    .map(|(x, _)| x.clone()),
            );
            skip.sort_unstable_by_key(|x| x.start);
            let mut start = 0;
            for x in skip.iter().cloned().chain(std::iter::once(stride..stride)) {
                if start < x.start {
                    let s = start..x.start;
                    if a[s.clone()] != b[s.clone()] {
                        return Err(start_row + r + d);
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
