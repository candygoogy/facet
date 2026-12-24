//! Vertical stitching of packed four-byte pixels, independent of capture and UI.
//!
//! The page's own report says how far it scrolled; rows that show the same in both views
//! confirm it. A page row is seen in several views, and what floats over the page covers it
//! near the view's edges. So each view takes over from the one before near the middle of the
//! two, at a row that both show alike. A difference decides which view a row comes from. It
//! never stops the run: only a place that cannot be known does.
//!
//! Crop scrollbar tracks before submission. Never mix guided and unguided frames.
#![forbid(unsafe_code)]

use std::collections::{HashMap, VecDeque};
use std::hash::{BuildHasherDefault, Hasher};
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

/// Always use [`Stitcher::finish`] to obtain the result, even after reaching the limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Accepted at this offset from the first frame. A view above the last one adds nothing.
    Accepted(usize),
    /// Its place is not known. With a guide, scroll back or retry after settling. Without
    /// one, stop.
    Lost,
    /// Wrong size or an unusable guide. Start a new run.
    Invalid,
    /// Storage limit reached. The last frame may have been partly consumed.
    Limit,
}

/// Pixels in one cell of a row's fingerprint.
const CELL: usize = 16;
/// Cells found nowhere else that must agree before they alone confirm a place.
const ENOUGH: u32 = 8;
/// The same, for a place the report does not name.
const PLENTY: u32 = 64;

/// One view as fingerprints: a hash for every [`CELL`] pixels of every row. Its lowest bit
/// says that the cell differs from the one above it: a flat cell proves no place.
struct View {
    cells: Vec<u64>,
    /// How bright each cell is.
    tone: Vec<u8>,
    parts: Vec<Part>,
    covers: Vec<Cover>,
    /// Parts seen moving with the page: they are its own.
    own: Vec<u64>,
}

/// A part that keeps its place in the view while the page moves under it.
#[derive(Clone)]
struct Cover {
    id: u64,
    /// Where it is in this view and where it was in the one before, clipped to the view.
    x: Range<usize>,
    y: Range<usize>,
    was: Range<usize>,
    /// It lies in the lower half: the last view shows it. Else the first one does.
    lower: bool,
    /// The pixels show it standing still too.
    seen: bool,
}

/// What [`Stitcher::near`] found when it could not confirm the report: the votes for every
/// distance from `-height`, and the near distance at which most agrees.
type Looked = (Vec<u32>, Option<(i64, Count)>);

/// How two views compare at one distance.
#[derive(Clone, Copy, Default)]
struct Count {
    same: u32,
    other: u32,
    /// Cells that differ, flat ones included.
    unlike: u32,
}

/// An incremental stitcher. Keeps the output, and of the views only the last one's
/// fingerprints.
pub struct Stitcher {
    width: usize,
    height: usize,
    limit: usize,
    /// Cells in a row.
    cells: usize,
    rows: Vec<Box<[u8]>>,
    /// Report's position of the first frame's top, as the last report has it.
    base: Option<f64>,
    /// The base before the pixels contradicted a report. If that report was only from
    /// another moment than its frame, this one still holds. Kept until a frame shows it,
    /// or until [`Self::accept_pending`].
    before: Option<f64>,
    last: Option<View>,
    /// The last view's offset, and the row of it from which the output shows it.
    off: usize,
    seam: usize,
    pending: Vec<(u64, usize)>,
    accepted_blank: Vec<u64>,
    allocation_failed: bool,
    joined: bool,
    still: bool,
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
            cells: width.div_ceil(CELL),
            rows: Vec::new(),
            base: None,
            before: None,
            last: None,
            off: 0,
            seam: 0,
            pending: Vec::new(),
            accepted_blank: Vec::new(),
            allocation_failed: false,
            joined: false,
            still: false,
        })
    }

    /// Pictures that show whole in the last view and are still blank, with their top rows
    /// relative to the first frame. Worth waiting for in place.
    pub fn pending_media(&self) -> &[(u64, usize)] {
        &self.pending
    }

    /// The last joined frame shows another place than its report. A window that is late with
    /// its picture shows the reported place soon; a page that changed its length never does.
    pub fn late(&self) -> bool {
        self.before.is_some()
    }

    /// After the load deadline, take pictures that are still blank as they are, and the
    /// place that the pixels show.
    pub fn accept_pending(&mut self) {
        self.before = None;
        self.accepted_blank
            .extend(self.pending.drain(..).map(|(id, _)| id));
    }

    /// Whether a storage limit was caused by failure to allocate output rows.
    pub fn allocation_failed(&self) -> bool {
        self.allocation_failed
    }

    /// Consume the run. An unjoined first frame gives nothing: the caller has it. Without
    /// guides, withhold the last viewport unless the caller supplied an identical settled
    /// frame. Each pixel has four bytes.
    pub fn finish(self) -> Vec<Box<[u8]>> {
        self.finish_with_cut().0
    }

    /// Return the joined rows and the number withheld from their end.
    pub fn finish_with_cut(mut self) -> (Vec<Box<[u8]>>, usize) {
        if !self.joined {
            return (Vec::new(), 0);
        }
        let height = self.rows.len();
        if self.base.is_none() && !self.still {
            self.rows.truncate(height - self.height);
        }
        let cut = height - self.rows.len();
        (self.rows, cut)
    }

    // Allocate before touching any existing row. On failure the caller can still finish the
    // last accepted picture.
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

    /// Offer a packed frame. On a lost place, another frame can still bridge the gap.
    pub fn push(&mut self, pixels: &[u8], guide: Option<Guide>) -> Step {
        let stride = self.width * 4;
        if pixels.len() != stride * self.height || guide.as_ref().is_some_and(|g| !g.valid()) {
            return Step::Invalid;
        }
        if self.allocation_failed {
            return Step::Limit;
        }
        let position = guide.as_ref().map(|g| g.position);
        let (cells, tone) = self.fingerprint(pixels);
        let mut new = View {
            cells,
            tone,
            parts: guide.map_or(Vec::new(), |g| g.parts),
            covers: Vec::new(),
            own: Vec::new(),
        };
        let Some(old) = &self.last else {
            if !self.append(pixels) {
                return Step::Limit;
            }
            self.base = position;
            self.track_blank(pixels, &new);
            self.last = Some(new);
            return Step::Accepted(0);
        };
        if position.is_some() != self.base.is_some() {
            return Step::Invalid;
        }
        let d = match position.zip(self.base) {
            Some((at, base)) => {
                let by = |base: f64| (at - base).round() as i64 - self.off as i64;
                let mut reported = by(base);
                let mut d = None;
                // A window that has caught up shows another picture than before.
                if let Some(before) = self.before.filter(|_| old.cells != new.cells) {
                    d = self.near(old, &new, by(before)).ok();
                    if d.is_some() {
                        (reported, self.base, self.before) = (by(before), Some(before), None);
                    }
                }
                let Some(d) = d.or_else(|| self.place(old, &new, reported)) else {
                    return Step::Lost;
                };
                let off = self.off as i64 + d;
                if d != reported {
                    let far = (d - reported).abs() > 2;
                    if far {
                        // The report's parts are not where this frame shows them.
                        new.parts.clear();
                        self.before = self.before.or(self.base);
                    }
                    self.base = Some(at - off as f64);
                }
                if d < 0 || (d == 0 && self.pending.is_empty()) {
                    return Step::Accepted(off.max(0) as usize);
                }
                d as usize
            }
            None => {
                self.still = old.cells == new.cells;
                match self.blind(old, &new) {
                    Some(d) => d,
                    None => return Step::Lost,
                }
            }
        };
        if self.rows.len() == self.limit {
            return Step::Limit;
        }
        new.covers = self.covers(old, &new, d);
        let sides = self.sides(old, &new, d);
        new.covers.extend(sides);
        let own = new.parts.iter().filter(|p| {
            old.own.contains(&p.id)
                || (d > 2
                    && old
                        .parts
                        .iter()
                        .any(|q| q.id == p.id && (q.y.start - p.y.start - d as i32).abs() <= 1))
        });
        new.own = own.map(|p| p.id).collect();
        let seam = if d == 0 {
            self.seam
        } else {
            self.seam(old, &new, d)
        };
        // The rows this view adds come first: without the memory for them nothing changes.
        let off = self.off + d;
        let (before, end) = (self.rows.len(), (off + self.height).min(self.limit));
        if !self.append(&pixels[(before - off) * stride..(end - off) * stride]) {
            return Step::Limit;
        }
        let Some(old) = self.last.take() else {
            return Step::Invalid;
        };
        self.lay(pixels, &old, &new, d, seam, before);
        (self.off, self.seam) = (off, seam);
        self.joined |= d > 0;
        self.track_blank(pixels, &new);
        self.last = Some(new);
        if end == self.limit {
            Step::Limit
        } else {
            Step::Accepted(off)
        }
    }

    fn fingerprint(&self, pixels: &[u8]) -> (Vec<u64>, Vec<u8>) {
        let mut tone = Vec::with_capacity(self.cells * self.height);
        let mut cells: Vec<u64> = Vec::with_capacity(self.cells * self.height);
        for row in pixels.chunks_exact(self.width * 4) {
            for cell in row.chunks(CELL * 4) {
                let mut h = 0x9E37_79B9_7F4A_7C15u64;
                let (words, rest) = cell.as_chunks::<8>();
                let mut green = 0;
                for w in words {
                    h = (h ^ u64::from_le_bytes(*w)).wrapping_mul(0xD6E8_FEB8_6659_FD93);
                    h ^= h >> 32;
                    green += u32::from(w[1]) + u32::from(w[5]);
                }
                for b in rest {
                    h = (h ^ u64::from(*b)).wrapping_mul(0xD6E8_FEB8_6659_FD93);
                    h ^= h >> 32;
                }
                let above = cells.len().checked_sub(self.cells).map(|i| cells[i]);
                let detail = above.is_some_and(|a| (a ^ h) > 1);
                cells.push(h & !1 | u64::from(detail));
                tone.push((green * 4 / cell.len() as u32) as u8);
            }
        }
        (cells, tone)
    }

    /// The rows of the new view that the old one shows too, when the page moved by `d`.
    fn overlap(&self, d: i64) -> Range<usize> {
        let h = self.height as i64;
        (-d).clamp(0, h) as usize..(h - d).clamp(0, h) as usize
    }

    fn count_row(&self, old: &View, new: &View, d: i64, r: usize, hide: &[bool]) -> Count {
        let n = self.cells;
        let was = (r as i64 + d) as usize * n;
        let mut c = Count::default();
        for (k, (a, b)) in new.cells[r * n..(r + 1) * n]
            .iter()
            .zip(&old.cells[was..was + n])
            .enumerate()
        {
            if hide[r * n + k] {
                continue;
            }
            let detail = ((a | b) & 1) as u32;
            if (a ^ b) <= 1 {
                c.same += detail;
            } else {
                c.other += detail;
                c.unlike += 1;
            }
        }
        c
    }

    fn count(&self, old: &View, new: &View, d: i64, hide: &[bool]) -> Count {
        self.overlap(d).fold(Count::default(), |sum, r| {
            let c = self.count_row(old, new, d, r, hide);
            Count {
                same: sum.same + c.same,
                other: sum.other + c.other,
                unlike: sum.unlike + c.unlike,
            }
        })
    }

    /// How far the page moved between two views, near `reported` when the pixels allow it.
    fn place(&self, old: &View, new: &View, reported: i64) -> Option<i64> {
        let (votes, best) = match self.near(old, new, reported) {
            Ok(d) => return Some(d),
            Err(looked) => looked,
        };
        // The page's content moved by itself, or the report was from another moment: one
        // distance stands out, and most of what the views share agrees there.
        let h = self.height as i64;
        let at = |d: i64| votes[(d + h) as usize];
        let far = |a: i64, b: i64| (a - b).abs() > 2;
        let other = (1 - h..h)
            .filter(|d| *d != 0 && far(*d, reported))
            .max_by_key(|&d| at(d))
            .filter(|&d| at(d) >= PLENTY)
            .filter(|&d| (1 - h..h).all(|e| e == 0 || !far(e, d) || at(e) * 4 < at(d)));
        if let Some(d) = other {
            // What stands still fits at a pattern's own distance too.
            let still = new.cells.iter().zip(&old.cells);
            let still: Vec<bool> = still.map(|(a, b)| (a ^ b) <= 1).collect();
            let c = self.count(old, new, d, &still);
            if c.same >= c.other {
                return Some(d);
            }
        }
        let (d, c) = best?;
        // Rows that all look alike still have to agree at the reported place.
        if c.same >= ENOUGH && c.same >= 9 * c.other {
            return Some(d);
        }
        let hide = self.hidden(
            &self.covers(old, new, reported.clamp(0, h) as usize),
            reported,
        );
        // A window can show its old picture for a moment after the report has moved on.
        let shows = |r: usize, k: usize| new.cells[r * self.cells + k] & 1 == 1;
        if old.cells == new.cells
            && self
                .overlap(reported)
                .any(|r| (0..self.cells).any(|k| shows(r, k) && !hide[r * self.cells + k]))
        {
            return None;
        }
        // One colour, or only what stands still: the pixels say nothing about the place.
        let against = self
            .overlap(reported)
            .flat_map(|r| (0..self.cells).map(move |k| r * self.cells + k))
            .filter(|&i| !hide[i])
            .filter(|&i| {
                let a = new.cells[i];
                let b = old.cells[(i as i64 + reported * self.cells as i64) as usize];
                (a ^ b) > 1 && (a | b) & 1 == 1 && (a ^ old.cells[i]) > 1
            })
            .count();
        if reported.abs() < h && against < ENOUGH as usize {
            return Some(reported);
        }
        // Text on something see-through over a background that stands still is never the
        // same twice, but nearly.
        self.alike(old, new, reported).then_some(reported)
    }

    /// The reported distance, or one a pixel or two from it, when the pixels confirm it;
    /// else the votes for every distance and the best of the near ones.
    fn near(&self, old: &View, new: &View, reported: i64) -> Result<i64, Looked> {
        let h = self.height as i64;
        // One pixel of rounding at either end.
        let near: Vec<i64> = [0, -1, 1, -2, 2]
            .iter()
            .map(|by| reported + by)
            .filter(|d| d.abs() < h && (*d > 0) == (reported > 0))
            .collect();
        let hide = self.hidden(
            &self.covers(old, new, reported.clamp(0, h) as usize),
            reported,
        );
        let mut best: Option<(i64, Count)> = None;
        for &d in &near {
            let c = self.count(old, new, d, &hide);
            if c.unlike == 0 && c.same > 0 {
                return Ok(d);
            }
            if best.is_none_or(|(_, b)| c.same > b.same) {
                best = Some((d, c));
            }
        }
        // Something differs. What decides is detail that each view shows only once.
        let votes = self.votes(old, new);
        let at = |d: i64| votes[(d + h) as usize];
        let voted = near
            .iter()
            .copied()
            .max_by_key(|&d| (at(d), -(d - reported).abs()));
        let sure = voted.map_or(0, at);
        let most = (1 - h..h)
            .filter(|d| *d != 0 && !near.contains(d))
            .map(at)
            .max()
            .unwrap_or(0);
        match voted {
            Some(d) if sure >= ENOUGH && (most < PLENTY || most <= 4 * sure) => Ok(d),
            _ => Err((votes, best)),
        }
    }

    /// Whether the two views' brightness agrees clearly better at a distance than around it.
    fn alike(&self, old: &View, new: &View, d: i64) -> bool {
        const AROUND: i64 = 40;
        // Only cells that did not stand still say how far the page moved.
        let n = self.cells;
        let moved: Vec<bool> = (0..new.cells.len())
            .map(|i| (new.cells[i] ^ old.cells[i]) > 1)
            .collect();
        let off = |d: i64| {
            let (mut sum, mut count) = (0u64, 0u64);
            for i in self.overlap(d).flat_map(|r| r * n..(r + 1) * n) {
                if moved[i] {
                    let was = (i as i64 + d * n as i64) as usize;
                    sum += u64::from(new.tone[i].abs_diff(old.tone[was]));
                    count += 1;
                }
            }
            sum * 1000 / count.max(1)
        };
        let here = (d - 2..=d + 2).map(off).min().unwrap_or(0);
        let mut around: Vec<u64> = (d - AROUND..=d + AROUND)
            .filter(|e| (e - d).abs() > 2)
            .map(off)
            .collect();
        around.sort_unstable();
        here < around[0] && here * 3 < around[around.len() / 2] * 2
    }

    /// For every distance (from `-height`), the cells that both views show exactly once in
    /// their column and that lie that far apart.
    fn votes(&self, old: &View, new: &View) -> Vec<u32> {
        const TWICE: u32 = u32::MAX;
        // What stands still in both says nothing about how far the page moved.
        let index = |view: &View, other: &View| {
            let mut rows: HashMap<u64, u32, BuildHasherDefault<Plain>> = HashMap::default();
            for (i, cell) in view
                .cells
                .iter()
                .enumerate()
                .filter(|(i, c)| **c & 1 == 1 && (**c ^ other.cells[*i]) > 1)
            {
                let key = cell ^ (i % self.cells) as u64;
                rows.entry(key)
                    .and_modify(|r| *r = TWICE)
                    .or_insert((i / self.cells) as u32);
            }
            rows
        };
        let mut votes = vec![0; self.height * 2];
        let was = index(old, new);
        for (key, now) in index(new, old) {
            if now != TWICE
                && let Some(&before) = was.get(&key).filter(|r| **r != TWICE)
            {
                votes[(before + self.height as u32 - now) as usize] += 1;
            }
        }
        votes
    }

    /// Without a report: the one distance at which everything agrees, in the nearer half.
    fn blind(&self, old: &View, new: &View) -> Option<usize> {
        if self.still {
            return None;
        }
        let same = |d: usize| {
            let n = self.cells;
            let (a, b) = (&new.cells[..(self.height - d) * n], &old.cells[d * n..]);
            a.iter().zip(b).all(|(a, b)| (a ^ b) <= 1)
                && a.iter().zip(b).skip(n).any(|(a, _)| a & 1 == 1)
        };
        let mut fits = (1..self.height).filter(|d| same(*d));
        fits.next()
            .filter(|d| fits.next().is_none() && *d < self.height.div_ceil(2))
    }

    /// Parts that kept their place in the view, or nearly, while the page moved by `d`.
    fn covers(&self, old: &View, new: &View, d: usize) -> Vec<Cover> {
        let (w, h) = (self.width as i32, self.height as i32);
        let clip =
            |r: &Range<i32>, end: i32| r.start.clamp(0, end) as usize..r.end.clamp(0, end) as usize;
        let known = |p: &Part| old.covers.iter().any(|c| c.id == p.id);
        let mut found = Vec::new();
        for p in &new.parts {
            let Some(q) = old.parts.iter().find(|q| q.id == p.id) else {
                continue;
            };
            // A sticky part first moves up a little, until it sticks.
            let rise = i64::from(q.y.start) - i64::from(p.y.start);
            let stays = rise.abs() <= 2 || (0..d as i64).contains(&rise);
            let (x, y) = (clip(&p.x, w), clip(&p.y, h));
            if !(stays && (rise + 2 < d as i64 || (known(p) && rise == 0)))
                || x.is_empty()
                || y.is_empty()
                || x.len() * y.len() * 5 > self.width * self.height * 2
            {
                continue;
            }
            let columns = x.start.div_ceil(CELL)..x.end / CELL;
            let (mut stood, mut moved) = (0, 0);
            for r in y.clone() {
                for k in columns.clone() {
                    let a = new.cells[r * self.cells + k];
                    let like = |by: i64| {
                        let r = r as i64 + by;
                        (0..self.height as i64).contains(&r) && {
                            let b = old.cells[r as usize * self.cells + k];
                            (a ^ b) <= 1 && (a | b) & 1 == 1
                        }
                    };
                    stood += u32::from(like(rise));
                    moved += u32::from(like(d as i64));
                }
            }
            // A frame around the page's own content stays too. What shows in it moves.
            if d > 0 && moved > stood {
                continue;
            }
            found.push(Cover {
                id: p.id,
                x,
                lower: y.start * 2 >= self.height,
                y,
                was: clip(&q.y, h),
                seen: stood > moved,
            });
        }
        // What belongs to a panel that shows in the first view stays with it.
        let panels = found.clone();
        for c in &mut found {
            c.lower &= !panels.iter().any(|p: &Cover| {
                !p.lower
                    && (p.x.start <= c.x.start && c.x.end <= p.x.end)
                    && (p.y.start <= c.y.start && c.y.end <= p.y.end)
            });
        }
        found
    }

    /// Columns beside the page that no report names: everything in them stood still.
    fn sides(&self, old: &View, new: &View, d: usize) -> Vec<Cover> {
        let n = self.cells;
        // Bars at the view's edges are no columns: the seam goes past them. And only where
        // the old view shows the page's own row too, one that stood still is told from one
        // that looks like it: sections as tall as the step all look alike.
        let inner = self.height / 8..(self.height - self.height / 8).min(self.height - d);
        // For every column, how much detail stood still; nothing where anything else did not.
        let mut count = vec![Some(0u32); n];
        for r in 0..self.height {
            for (k, stood) in count.iter_mut().enumerate() {
                let (a, b) = (new.cells[r * n + k], old.cells[r * n + k]);
                if (a ^ b) > 1 {
                    *stood = None;
                } else if let Some(stood) = stood
                    && a & 1 == 1
                    && inner.contains(&r)
                {
                    let along = (a ^ old.cells[(r + d) * n + k]) <= 1;
                    *stood += u32::from(!along);
                }
            }
        }
        let mut found: Vec<Cover> = Vec::new();
        let mut k = 0;
        while k < n {
            let run = count[k..].iter().take_while(|c| c.is_some()).count();
            let stood: u32 = count[k..k + run].iter().flatten().sum();
            let flat = |r: usize| (k..k + run).all(|k| new.cells[r * n + k] & 1 == 0);
            if stood >= ENOUGH && run * 5 <= n * 2 && (1..self.height).any(flat) {
                found.push(Cover {
                    // Not an id that a report gives.
                    id: u64::MAX - k as u64,
                    x: k * CELL..((k + run) * CELL).min(self.width),
                    y: 0..self.height,
                    was: 0..self.height,
                    lower: false,
                    seen: true,
                });
            }
            k += run + 1;
        }
        found
    }

    /// How far a part's shadow may reach past its box.
    fn reach(&self) -> usize {
        (self.height / 40).min(48)
    }

    fn wide(&self, r: &Range<usize>, end: usize) -> Range<usize> {
        r.start.saturating_sub(self.reach())..(r.end + self.reach()).min(end)
    }

    /// The columns that a cover and its shadow take. A panel as tall as the view has none.
    fn beside(&self, c: &Cover) -> Range<usize> {
        if c.y.len() == self.height {
            c.x.clone()
        } else {
            self.wide(&c.x, self.width)
        }
    }

    /// The new view's cells that lie under a cover in either view.
    fn hidden(&self, covers: &[Cover], d: i64) -> Vec<bool> {
        let mut hide = vec![false; self.cells * self.height];
        for c in covers {
            let x = self.beside(c);
            let x = x.start / CELL..x.end.div_ceil(CELL);
            let now = self.wide(&c.y, self.height);
            let was = self.wide(&c.was, self.height);
            let up = |r: usize| (r as i64 - d).clamp(0, self.height as i64) as usize;
            for r in now.chain(up(was.start)..up(was.end)) {
                hide[r * self.cells + x.start..r * self.cells + x.end].fill(true);
            }
        }
        hide
    }

    /// The row of the new view from which it takes over: near the middle of the two views,
    /// after rows that both show alike, and not through anything that differs.
    fn seam(&self, old: &View, new: &View, d: usize) -> usize {
        /// Rows with detail above the seam that are looked at.
        const ABOVE: usize = 16;
        let overlap = self.height - d;
        let hide = self.hidden(&new.covers, d as i64);
        let rows: Vec<Count> = (0..overlap)
            .map(|r| self.count_row(old, new, d as i64, r, &hide))
            .collect();
        let (same, other) = rows.iter().fold((0u64, 0u64), |(s, o), c| {
            (s + u64::from(c.same), o + u64::from(c.other))
        });
        let mut above = VecDeque::new();
        let (mut s, mut o) = (0u64, 0u64);
        let mut best = (u64::MAX, overlap / 2);
        for r in 0..=overlap {
            // Where the page's content moved by itself, nothing below that place agrees: a
            // seam there would drop rows or show them twice.
            if same == 0 || above.is_empty() || (s > 0 && s * (same + other) * 2 >= same * (s + o))
            {
                let cut = |r: Option<usize>| {
                    r.and_then(|r| rows.get(r))
                        .map_or(0, |c| u64::from(c.unlike.min(20)))
                };
                let far = r.abs_diff(overlap / 2) as u64;
                let cost = far + 20 * (cut(r.checked_sub(1)) + cut(Some(r)));
                if cost < best.0 {
                    best = (cost, r);
                }
            }
            let Some(c) = rows.get(r).filter(|c| c.same + c.other > 0) else {
                continue;
            };
            above.push_back((u64::from(c.same), u64::from(c.other)));
            (s, o) = (s + u64::from(c.same), o + u64::from(c.other));
            if above.len() > ABOVE
                && let Some((a, b)) = above.pop_front()
            {
                (s, o) = (s - a, o - b);
            }
        }
        best.1
    }

    /// Lays the new view over the output from its row `seam` down. The rows from `before`
    /// on are its own already.
    fn lay(&mut self, pixels: &[u8], old: &View, new: &View, d: usize, seam: usize, before: usize) {
        let off = self.off + d;
        let stride = self.width * 4;
        let overlap = self.height - d;
        let shifted = |c: &Cover| {
            let was = self.wide(&c.was, self.height);
            was.start.saturating_sub(d)..was.end.saturating_sub(d)
        };
        let meet = |a: &Range<usize>, b: &Range<usize>| a.start < b.end && b.start < a.end;
        // Places where the output is better than the new view, and the other way round.
        let mut keep: Vec<(Range<usize>, Range<usize>)> = Vec::new();
        let mut take: Vec<(Range<usize>, Range<usize>)> = Vec::new();
        for c in &new.covers {
            let (x, y) = (self.beside(c), self.wide(&c.y, self.height));
            let under = shifted(c);
            if !c.lower || (y.end <= overlap && !meet(&y, &under)) {
                keep.push((x.clone(), y.clone()));
            }
            if c.lower {
                take.push((x, under.start..under.end.min(y.start)));
            }
        }
        // Gone from the view, and never seen to move with the page: it floated there. Near
        // the top it may as well lie under a bar now.
        let top = (d + self.height / 8) as i32;
        let gone = |q: &&Part| q.y.start >= top && !old.own.contains(&q.id);
        for q in old.parts.iter().filter(gone) {
            let y = q.y.start.max(0) as usize..q.y.end.clamp(0, self.height as i32) as usize;
            let x = self.wide(&self.span(q), self.width);
            let y = self.wide(&y, self.height);
            let y = y.start.saturating_sub(d)..y.end.saturating_sub(d).min(seam);
            if !y.is_empty()
                && x.len() * y.len() * 5 <= self.width * self.height * 2
                && !new.parts.iter().any(|p| p.id == q.id)
                && !new
                    .covers
                    .iter()
                    .any(|c| meet(&self.beside(c), &x) && meet(&self.wide(&c.y, self.height), &y))
            {
                take.push((x, y));
            }
        }
        // A picture is taken whole from one view: it may play, or have loaded in between.
        for p in new.parts.iter().filter(|p| p.media) {
            if new.covers.iter().any(|c| c.id == p.id) {
                continue;
            }
            let x = self.span(p);
            let whole = |y: &Range<i32>, covers: &[Cover]| {
                y.start >= 0
                    && y.end <= self.height as i32
                    && !covers
                        .iter()
                        .any(|c| meet(&c.x, &x) && meet(&c.y, &(y.start as usize..y.end as usize)))
            };
            let up = d as i32;
            let q = old.parts.iter().find(|q| {
                q.media && q.x == p.x && q.y.len() == p.y.len() && {
                    (q.y.start - p.y.start - up).abs() <= 1
                }
            });
            let end = p.y.end.clamp(0, self.height as i32) as usize;
            if end <= seam {
                continue;
            }
            if whole(&p.y, &new.covers) {
                take.push((x, p.y.start as usize..end));
            } else if p.y.start < seam as i32 && q.is_some_and(|q| whole(&q.y, &old.covers)) {
                keep.push((x, seam..end));
            }
        }
        let mut kept = Vec::new();
        for r in seam..before.saturating_sub(off).min(self.height) {
            let row = &mut self.rows[off + r];
            kept.clear();
            // At a fractional scale a view's last row is a mixture with what is below it.
            let whole = off + r + 1 < before;
            for (x, _) in keep.iter().filter(|(_, y)| whole && y.contains(&r)) {
                kept.push((x.start * 4, row[x.start * 4..x.end * 4].to_vec()));
            }
            row.copy_from_slice(&pixels[r * stride..(r + 1) * stride]);
            for (x, was) in &kept {
                row[*x..x + was.len()].copy_from_slice(was);
            }
        }
        for (x, y) in &take {
            for r in y.clone() {
                if let Some(row) = self.rows.get_mut(off + r) {
                    let from = r * stride;
                    row[x.start * 4..x.end * 4]
                        .copy_from_slice(&pixels[from + x.start * 4..from + x.end * 4]);
                }
            }
        }
        // A panel as tall as the view shows once, in the first view. Below it stands its
        // background, not the panel again.
        for c in new.covers.iter().filter(|c| c.seen && !c.lower && d > 0) {
            let x = c.x.start * 4..c.x.end * 4;
            let line = |r: usize| &pixels[r * stride + x.start..r * stride + x.end];
            // The longest flat stretch.
            let (mut from, mut run, mut most) = (c.y.end - 1, 0, 0);
            for r in c.y.start + 1..c.y.end {
                run = if line(r) == line(r - 1) { run + 1 } else { 0 };
                if run > most {
                    (from, most) = (r, run);
                }
            }
            // The view's last row was not kept.
            let below = c.y.start.max(overlap.saturating_sub(1))..c.y.end;
            let taken = take.iter().filter(|(x, y)| meet(x, &c.x) && meet(y, &c.y));
            for (x, y) in taken
                .map(|(x, y)| (x.clone(), y.clone()))
                .chain([(c.x.clone(), below.clone())])
            {
                let x = x.start.max(c.x.start) * 4..x.end.min(c.x.end) * 4;
                for r in y.start.max(c.y.start)..y.end.min(c.y.end) {
                    if let Some(row) = self.rows.get_mut(off + r) {
                        row[x.clone()].copy_from_slice(&pixels[from * stride..][x.clone()]);
                    }
                }
            }
            // A bar at the foot of the view lies over the panel.
            for bar in new.covers.iter().filter(|b| b.lower && meet(&b.x, &c.x)) {
                let x = bar.x.start * 4..bar.x.end * 4;
                for r in bar.y.start.max(below.start)..bar.y.end {
                    if let Some(row) = self.rows.get_mut(off + r) {
                        row[x.clone()].copy_from_slice(&pixels[r * stride..][x.clone()]);
                    }
                }
            }
        }
    }

    /// Compare samples taken at one unchanged report: the same outside pictures, which may
    /// play, and outside what stands over the page.
    pub fn same_content(&self, a: &[u8], b: &[u8], g: &Guide) -> bool {
        let stride = self.width * 4;
        if a.len() != stride * self.height || b.len() != a.len() {
            return false;
        }
        if a == b {
            return true;
        }
        let covers = self.last.iter().flat_map(|v| &v.covers);
        let covered = |p: &Part| covers.clone().any(|c| c.id == p.id);
        let masks: Vec<&Part> = g.parts.iter().filter(|p| p.media || covered(p)).collect();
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
            for span in spans
                .iter()
                .map(|s| s.start * 4..s.end * 4)
                .chain(std::iter::once(stride..stride))
            {
                if start < span.start && left[start..span.start] != right[start..span.start] {
                    return false;
                }
                start = start.max(span.end);
            }
        }
        true
    }

    /// Notes the pictures that show whole but in one colour: they may still be loading.
    fn track_blank(&mut self, pixels: &[u8], view: &View) {
        /// Smaller ones are icons: nothing to wait for.
        const SMALL: usize = 40 * 40;
        self.accepted_blank
            .retain(|id| view.parts.iter().any(|p| p.id == *id));
        let stride = self.width * 4;
        self.pending = view
            .parts
            .iter()
            .filter(|p| {
                let x = self.span(p);
                p.media
                    && p.y.start >= 0
                    && p.y.end <= self.height as i32
                    && x.len() * p.y.len() >= SMALL
                    && !self.accepted_blank.contains(&p.id)
                    && !view.covers.iter().any(|c| c.id == p.id)
                    && {
                        let (dx, dy) = (x.len() / 8, p.y.len() / 8);
                        let rows = p.y.start as usize + dy..p.y.end as usize - dy;
                        let first = rows.start * stride + (x.start + dx) * 4;
                        let first = &pixels[first..first + 4];
                        rows.into_iter().all(|r| {
                            pixels[r * stride + (x.start + dx) * 4..r * stride + (x.end - dx) * 4]
                                .as_chunks::<4>()
                                .0
                                .iter()
                                .all(|px| px == first)
                        })
                    }
            })
            .map(|p| (p.id, self.off + p.y.start as usize))
            .collect();
    }

    /// The columns of a part that the view shows.
    fn span(&self, p: &Part) -> Range<usize> {
        let clip = |v: i32| v.clamp(0, self.width as i32) as usize;
        clip(p.x.start)..clip(p.x.end)
    }
}

/// Fingerprints are hashes already.
#[derive(Default)]
struct Plain(u64);

impl Hasher for Plain {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 = self.0.rotate_left(8) ^ u64::from(*b);
        }
    }

    fn write_u64(&mut self, n: u64) {
        self.0 = n.wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(26);
    }
}

#[cfg(test)]
mod tests;
