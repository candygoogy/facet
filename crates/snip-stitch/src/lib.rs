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

use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{BuildHasherDefault, Hasher};
use std::ops::Range;

mod motion;
pub use motion::measured_shift;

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
    /// Nothing was taken: the frame may be from before its report, or fits other places as
    /// well. Offer the next one, and say when its report has stood for long
    /// ([`Stitcher::stood`]).
    Wait,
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

/// Cells whose brightness must have been compared before that alone is certain.
const SHADES: u64 = 256;
/// Rows that a line of text may have: fewer that agree prove little.
const LINE: usize = 24;
/// Rows with detail in a stretch that joins two views after the page changed its length.
const LINES: usize = 8;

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
    /// The page changed its length, and the window may not have shown that yet.
    early: bool,
    /// It was taken again after something changed in place, and the picture has not all of that.
    renewed: bool,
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
    /// It stands in a column that shows nothing of the page but plain ground
    /// ([`Stitcher::columns`]).
    aside: bool,
    /// The whole of such a column: the row that shows its ground.
    ground: Option<usize>,
}

/// A part that kept its place in the view while the page changed its length: it stands there,
/// or something came in above it and pushed it back. Nothing told which.
#[derive(Clone, Copy)]
struct Guess {
    id: u64,
    /// It was taken for something that stands over the page.
    stands: bool,
}

/// How long the report that goes with a frame has stood.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stood {
    /// Long enough for a window that is not held up.
    Moment,
    /// Longer than any window is behind its report.
    Long,
}

/// How far the page moved between two views, while the window may be behind its report.
#[derive(Clone, Copy)]
enum Place {
    At(i64),
    /// The same, by rows that were in doubt themselves: the window went as far as the report
    /// from where it stood when they were taken, so it was not behind then.
    Proven(i64),
    /// Other places fit as well, and at every one of them the new rows only go on with what
    /// repeats: taken, to be shown again by the next view.
    Alike(i64),
    /// Certain only once the report has stood for long.
    Unsure(i64),
    /// Not where the report says: much that both views show fits there and nowhere else. The
    /// page moved by itself, or the window is behind and shows an earlier place.
    Found(i64),
    /// Nothing shows in what both have, as in a plain band of colour.
    Plain(i64),
    /// Some rows were never shown: nothing can be joined here.
    Gap,
}

/// What says nothing about the place: cells of the new view and of the old one.
struct Mute {
    new: Vec<bool>,
    old: Vec<bool>,
}

/// How two views compare at one distance.
#[derive(Clone, Copy, Default)]
struct Count {
    same: u32,
    other: u32,
    /// Cells that differ, flat ones included.
    unlike: u32,
}

impl Count {
    fn add(&mut self, a: u64, b: u64) {
        if (a ^ b) <= 1 {
            // An edge in both. Blank paper below a line of text is like blank paper anywhere.
            self.same += (a & b & 1) as u32;
        } else {
            self.other += ((a | b) & 1) as u32;
            self.unlike += 1;
        }
    }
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
    /// The page's length when the last view's rows were taken: while it is the same, the report
    /// says where a view goes in the picture.
    extent: f64,
    /// How long the next frame's report has stood.
    stood: Option<Stood>,
    /// The first row that only looks right: the next view shows it and what follows again.
    doubt: Option<usize>,
    /// The report alone names no place, until a view fits firmly where it says. A view that was
    /// not behind fitted nowhere, or the last one fitted where no report had it: the page moved
    /// by itself, or that window was behind and `base` is off by as much.
    broken: bool,
    last: Option<View>,
    /// The last view's offset, and the row of it from which the output shows it.
    off: usize,
    seam: usize,
    /// The output's first row that is from the page as it is at `extent`: above it something may
    /// have come or gone since. A later view shows those rows no more, whatever it shows there.
    since: usize,
    /// The picture may have a fault: the page changed, and a view was taken at a place that
    /// nothing proved.
    unproven: bool,
    /// Output rows where a view showed plainly more than the picture has, as a photo that came
    /// only after they were taken.
    stale: Vec<Range<usize>>,
    /// The page shows more in place of the last view than the picture, and nothing proves that
    /// it stands there.
    unsettled: bool,
    /// Parts of which no later view has told yet whether they stand or move.
    guessed: Vec<Guess>,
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
            extent: 0.0,
            stood: None,
            doubt: None,
            broken: false,
            last: None,
            off: 0,
            seam: 0,
            since: 0,
            unproven: false,
            stale: Vec::new(),
            unsettled: false,
            guessed: Vec::new(),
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

    /// How long the report of the next frame has stood. What a frame shows after a long time
    /// is the page's own doing, not a window that is behind.
    pub fn stood(&mut self, stood: Stood) {
        self.stood = Some(stood);
    }

    /// The last rows go by the report alone. Offer the same view again before the end.
    pub fn in_doubt(&self) -> bool {
        self.doubt.is_some()
    }

    /// The page changed while it was scrolled, and the picture may have a fault there that
    /// nothing else tells of. For the end of a run: a later view may clear it up.
    pub fn doubtful(&self) -> bool {
        self.joined
            && (self.unproven
                || self.unsettled
                || !self.stale.is_empty()
                || !self.guessed.is_empty())
    }

    /// After the load deadline, take pictures that are still blank as they are.
    pub fn accept_pending(&mut self) {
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
        // What no later view confirmed may be from before the window had caught up.
        self.rows.truncate(self.doubt.unwrap_or(height));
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

    /// Takes the last view again when the page still stands there and something changed in
    /// place (pictures that loaded, text that faded in), or when something loaded above the view
    /// and the browser held the same pixels in their place.
    ///
    /// The picture gets what came where it showed nothing, or next to nothing, and showed it as
    /// the last view did. Else it keeps its rows, and the next view is cut against them and
    /// not against the view that was taken again. `self.off` never moves. An in-place refresh
    /// needs `reported == 0`, a page as long as before, and pixels that prove no move and allow
    /// no other. Returns whether the view was taken.
    pub fn renew(&mut self, pixels: &[u8], guide: &Guide) -> bool {
        if pixels.len() != self.width * 4 * self.height
            || !guide.valid()
            || self.doubt.is_some()
            || !self.pending.is_empty()
            || self.allocation_failed
            || self.rows.len() == self.limit
        {
            return false;
        }
        let Some(base) = self.base else {
            return false;
        };
        let reported = (guide.position - base).round() as i64 - self.off as i64;
        let grown = (guide.extent - self.extent).round() as i64;
        let Some(new) = self.again(pixels, guide, reported, grown) else {
            return false;
        };
        if grown.abs() > 2 {
            self.base = Some(guide.position - self.off as f64);
            self.extent = guide.extent;
        }
        let Some(old) = self.last.take() else {
            return false;
        };
        self.last = Some(self.fill_in(pixels, &old, new));
        true
    }

    /// The last view as it is now, if it is proven to be that.
    fn again(&mut self, pixels: &[u8], guide: &Guide, reported: i64, grown: i64) -> Option<View> {
        let old = self.last.as_ref()?;
        let anchored = grown.abs() > 2 && (reported - grown).abs() <= 2;
        if reported != 0 && !anchored {
            return None;
        }
        // Reject when shared non-cover DOM parts contradict an in-place or anchored refresh:
        // - on scroll anchoring (content added strictly above the view), visible parts keep
        //   their exact screen Y, so any moved/resized part (e.g. a real scroll while the
        //   window frame was stale) or zero confirmed parts rejects;
        // - on an in-place visual refresh, any resized media part (an unreserved photo
        //   expanding before `extent` updated) or a majority of moved parts rejects, while
        //   allowing a revealing card (`translateY(60px) -> 0`) to finish sliding in when the
        //   rest of the view stands still.
        let non_cover = |p: &Part| !old.covers.iter().any(|c| c.id == p.id);
        let (mut confirmed_parts, mut moved_parts) = (0usize, 0usize);
        for q in old.parts.iter().filter(|p| non_cover(p)) {
            if let Some(p) = guide.parts.iter().find(|p| p.id == q.id) {
                let resized = ((p.y.end - p.y.start) - (q.y.end - q.y.start)).abs() > 2;
                let moved = (p.y.start - q.y.start).abs() > 2 || (p.y.end - q.y.end).abs() > 2;
                if resized && (anchored || p.media || q.media) {
                    return None;
                }
                if moved {
                    if anchored {
                        return None;
                    }
                    moved_parts += 1;
                } else {
                    confirmed_parts += 1;
                }
            }
        }
        if anchored
            && old.parts.iter().any(&non_cover)
            && guide.parts.iter().any(&non_cover)
            && confirmed_parts == 0
        {
            return None;
        }
        if !anchored && moved_parts > 0 && moved_parts > confirmed_parts {
            return None;
        }
        let (cells, tone) = self.fingerprint(pixels);
        let mute = self.mute(&old.covers);
        let same_unmuted = cells
            .iter()
            .zip(&old.cells)
            .zip(&mute.new)
            .all(|((a, b), m)| *m || a == b);
        if same_unmuted {
            let has_detail = cells.iter().zip(&mute.new).any(|(c, m)| *c & 1 == 1 && !*m);
            self.unsettled = false;
            return (anchored && has_detail).then(|| View {
                cells: old.cells.clone(),
                tone: old.tone.clone(),
                parts: guide.parts.clone(),
                covers: old.covers.clone(),
                own: old.own.clone(),
                ..*old
            });
        }
        // An in-place visual refresh never hides an unanchored page-length change.
        if !anchored && (reported != 0 || grown.abs() > 2) {
            return None;
        }
        let new = View {
            cells,
            tone,
            parts: guide.parts.clone(),
            covers: old.covers.clone(),
            own: old.own.clone(),
            ..*old
        };
        // Until something proves that the page stands here: it may show more by now.
        self.unsettled = !anchored
            && !self
                .came(old, &new, 0, 0..self.height, &mute.new)
                .is_empty();
        let votes = self.votes(old, &new, &mute);
        let here = votes[self.height];
        let other = votes
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != self.height)
            .map(|(_, &v)| v)
            .max()
            .unwrap_or(0);
        if here < PLENTY || other.saturating_mul(8) > here {
            return None;
        }
        let every = (self.height / 400).max(1);
        let c0 = self.count((old, &new), 0, &mute, every, u32::MAX)?;
        if c0.same < PLENTY / every as u32 || c0.unlike == 0 {
            return None;
        }
        // Reject if the changed detailed pixels came from another row (an unannounced scroll,
        // a shifted card list behind a fixed backdrop, or an unreserved layout shift) rather
        // than arriving in place.
        let mut changed_new: Vec<(usize, usize, u64)> = Vec::new();
        let mut changed_old: Vec<(usize, usize, u64)> = Vec::new();
        for y in (0..self.height).step_by(every) {
            for x in 0..self.cells {
                let i = y * self.cells + x;
                if mute.new[i] || mute.old[i] || old.cells[i] == new.cells[i] {
                    continue;
                }
                if new.cells[i] & 1 == 1 {
                    changed_new.push((y, x, new.cells[i]));
                }
                if old.cells[i] & 1 == 1 {
                    changed_old.push((y, x, old.cells[i]));
                }
            }
        }
        let sample_cap = 256usize;
        let step_new = (changed_new.len() / sample_cap).max(1);
        let sampled_new: Vec<_> = changed_new.iter().step_by(step_new).copied().collect();
        let step_old = (changed_old.len() / sample_cap).max(1);
        let sampled_old: Vec<_> = changed_old.iter().step_by(step_old).copied().collect();
        let h = self.height as i64;
        for e in (-(h - 1)..h).filter(|&e| e != 0) {
            if !sampled_new.is_empty() {
                let moved = sampled_new
                    .iter()
                    .filter(|&&(y, x, val)| {
                        let oy = y as i64 + e;
                        (0..h).contains(&oy) && old.cells[oy as usize * self.cells + x] == val
                    })
                    .count();
                if moved >= ENOUGH as usize && moved.saturating_mul(4) >= sampled_new.len() {
                    return None;
                }
            }
            if !sampled_old.is_empty() {
                let moved = sampled_old
                    .iter()
                    .filter(|&&(y, x, val)| {
                        let ny = y as i64 - e;
                        (0..h).contains(&ny) && new.cells[ny as usize * self.cells + x] == val
                    })
                    .count();
                if moved >= ENOUGH as usize && moved.saturating_mul(4) >= sampled_old.len() {
                    return None;
                }
            }
            if votes[(e + h) as usize] >= ENOUGH {
                let (here_v, there_v, _) = self.versus((old, &new), 0, e, &mute);
                if there_v >= ENOUGH && there_v.saturating_mul(4) >= here_v {
                    return None;
                }
            }
        }
        self.unsettled = false;
        Some(new)
    }

    /// Gives the picture what came in place since the last view, where it shows nothing or next
    /// to nothing and what it shows is that view's.
    fn fill_in(&mut self, pixels: &[u8], old: &View, mut new: View) -> View {
        let Some(has) = self.output(self.off) else {
            return new;
        };
        let n = self.cells;
        let hide = self.mute(&new.covers).new;
        let changed = |i: usize| !hide[i] && (old.cells[i] ^ new.cells[i]) > 1;
        let same = |i: usize| (old.cells[i] ^ has.cells[i]) <= 1;
        for rows in self.came(&has, &new, 0, 0..self.height, &hide) {
            let cells = (rows.start * n..rows.end * n).filter(|i| changed(*i));
            // All of it, or some of it is from elsewhere.
            let all = cells.clone().all(same);
            for i in cells.filter(|_| all) {
                let (r, x) = (
                    i / n,
                    i % n * CELL * 4..((i % n + 1) * CELL).min(self.width) * 4,
                );
                let from = r * self.width * 4;
                self.rows[self.off + r][x.clone()]
                    .copy_from_slice(&pixels[from + x.start..from + x.end]);
            }
            let rows = self.off + rows.start..self.off + rows.end;
            self.stale
                .retain(|s| !all || s.start < rows.start || s.end > rows.end);
            if !all {
                self.stale.push(rows);
            }
        }
        let has = self.output(self.off);
        new.renewed = has.is_some_and(|has| {
            (0..new.cells.len()).any(|i| {
                (changed(i) || old.renewed && !hide[i]) && (has.cells[i] ^ new.cells[i]) > 1
            })
        });
        new
    }

    /// Whether some lines' height of a view is not what the picture has there.
    fn lacks(&self, off: usize, new: &View, hide: &[bool]) -> bool {
        let Some(has) = self.output(off) else {
            return false;
        };
        (0..self.height).step_by(LINE).any(|top| {
            let rows = top..(top + LINE).min(self.height);
            let c = rows.fold(Count::default(), |mut sum, r| {
                let c = self.count_row(&has, new, 0, r, hide);
                (sum.same, sum.other) = (sum.same + c.same, sum.other + c.other);
                sum
            });
            c.other >= PLENTY && c.same * 4 <= c.other
        })
    }

    /// The output's rows from one on, as a view.
    fn output(&self, off: usize) -> Option<View> {
        let rows = self.rows.get(off..off + self.height)?;
        let (cells, tone) = self.fingerprint(&rows.concat());
        Some(View {
            cells,
            tone,
            parts: Vec::new(),
            covers: Vec::new(),
            own: Vec::new(),
            early: false,
            renewed: false,
        })
    }

    /// Where, within some rows of the new view, it shows plainly more than another does at a
    /// distance: something loaded or faded in there. Something else instead of what was there,
    /// as a clock or a film has it, is no more than that.
    fn came(
        &self,
        was: &View,
        new: &View,
        d: usize,
        within: Range<usize>,
        hide: &[bool],
    ) -> Vec<Range<usize>> {
        type Sums = [[u32; 2]; 3];
        let n = self.cells;
        let step = |v: &View, i: usize| u32::from(v.tone[i].abs_diff(v.tone[i.saturating_sub(n)]));
        let add = |sum: &mut Sums, more: &Sums| {
            for (sum, more) in sum.as_flattened_mut().iter_mut().zip(more.as_flattened()) {
                *sum += more;
            }
        };
        // Rows, and for each column the cells that changed: those with detail, those with it in
        // one view only, and how strong it is.
        let mut found: Vec<(Range<usize>, Vec<Sums>)> = Vec::new();
        for r in within {
            let (mut row, mut any) = (vec![Sums::default(); n], false);
            for (k, sums) in row.iter_mut().enumerate() {
                let (now, before) = (r * n + k, (r + d) * n + k);
                if hide[now] || (new.cells[now] ^ was.cells[before]) <= 1 {
                    continue;
                }
                any = true;
                let pair = [(was, before), (new, now)];
                let has = pair.map(|(v, i)| (v.cells[i] & 1) as u32);
                for (at, (v, i)) in pair.into_iter().enumerate() {
                    sums[0][at] = has[at];
                    sums[1][at] = has[at] & !has[1 - at];
                    sums[2][at] = step(v, i);
                }
            }
            if !any {
                continue;
            }
            match found.last_mut() {
                Some((rows, sums)) if r - rows.end < LINE => {
                    rows.end = r + 1;
                    for (sum, row) in sums.iter_mut().zip(&row) {
                        add(sum, row);
                    }
                }
                _ => found.push((r..r + 1, row)),
            }
        }
        let plainly = |columns: &[Sums]| {
            let mut sums = Sums::default();
            columns.iter().for_each(|column| add(&mut sums, column));
            let [detail, only, strong] = sums;
            let more = |c: [u32; 2], by: u32| c[0] * by <= c[1];
            detail[1] >= PLENTY
                && (more(detail, 4) || more(strong, 4) || (more(only, 4) && more(strong, 2)))
        };
        // One of several pictures side by side counts on its own: another may only have changed.
        found.retain(|(_, columns)| {
            plainly(columns) || (columns.split(|column| *column == Sums::default())).any(plainly)
        });
        found.into_iter().map(|(rows, ..)| rows).collect()
    }

    /// The new view's cells that do not compare as rows of the page: what lies under a cover in
    /// either view, and what stands at the top or the foot without a name.
    fn bare(&self, old: &View, new: &View, d: usize) -> Vec<bool> {
        let mut hide = self.hidden(&new.covers, d as i64);
        for (i, bar) in self.standing(old, new).into_iter().enumerate() {
            let stands = new.cells[i] & 1 == 1 && (old.cells[i] ^ new.cells[i]) <= 1;
            hide[i] |= bar || stands;
        }
        hide
    }

    /// Offer a packed frame. On a lost place, another frame can still bridge the gap.
    pub fn push(&mut self, pixels: &[u8], guide: Option<Guide>) -> Step {
        self.join(pixels, guide, None)
    }

    /// Try a frame in flight. Its scroll report is only approximate. Require
    /// the normal full comparison to independently confirm the measured shift
    /// before touching the output. Waiting, standing or guessing cannot promote it.
    pub fn push_moving(&mut self, pixels: &[u8], guide: Guide, shift: usize) -> Step {
        if self.last.is_none() || self.doubt.is_some() || !self.pending.is_empty() || shift == 0 {
            return Step::Wait;
        }
        self.join(pixels, Some(guide), Some(shift))
    }

    fn join(&mut self, pixels: &[u8], guide: Option<Guide>, moving: Option<usize>) -> Step {
        let stride = self.width * 4;
        if pixels.len() != stride * self.height || guide.as_ref().is_some_and(|g| !g.valid()) {
            return Step::Invalid;
        }
        if self.allocation_failed {
            return Step::Limit;
        }
        let stood = self.stood.take();
        let position = guide.as_ref().map(|g| g.position);
        let extent = guide.as_ref().map_or(0.0, |g| g.extent);
        let (cells, tone) = self.fingerprint(pixels);
        let mut new = View {
            cells,
            tone,
            parts: guide.map_or(Vec::new(), |g| g.parts),
            covers: Vec::new(),
            own: Vec::new(),
            early: false,
            renewed: false,
        };
        let Some(old) = &self.last else {
            if !self.append(pixels) {
                return Step::Limit;
            }
            (self.base, self.extent) = (position, extent);
            self.track_blank(pixels, &new);
            self.last = Some(new);
            return Step::Accepted(0);
        };
        if position.is_some() != self.base.is_some() {
            return Step::Invalid;
        }
        let (mut alike, mut grown, mut base, mut astray) = (false, 0, self.base, false);
        let mut unproven = false;
        let d = match position.zip(self.base) {
            Some((at, from)) => {
                let d;
                let reported = (at - from).round() as i64 - self.off as i64;
                grown = (extent - self.extent).round() as i64;
                let long = stood == Some(Stood::Long);
                let place = self.place(old, &new, reported, grown);
                if let Some(shift) = moving
                    && (grown != 0
                        || shift as i64 != reported
                        || !matches!(place, Some(Place::At(d)) if d == reported))
                {
                    return Step::Wait;
                }
                // What is in doubt must show in this view, and in the next one unless this
                // one ends the doubt.
                let doubt = self.doubt;
                let shown = |by: i64| doubt.is_none_or(|r| r as i64 >= self.off as i64 + by);
                // Another step like this one has to show the rows that this one adds.
                let end = self.off + self.height;
                let again = |d: i64| doubt.unwrap_or(end) as i64 >= self.off as i64 + 2 * d;
                (d, alike) = match place {
                    Some(Place::Gap) => return Step::Lost,
                    Some(Place::Alike(_) | Place::Unsure(_) | Place::Plain(_)) if self.broken => {
                        return if stood.is_some() {
                            Step::Lost
                        } else {
                            Step::Wait
                        };
                    }
                    Some(Place::Proven(d)) if doubt.is_some_and(|r| r >= self.off) => (d, false),
                    Some(
                        Place::At(d)
                        | Place::Proven(d)
                        | Place::Alike(d)
                        | Place::Unsure(d)
                        | Place::Found(d)
                        | Place::Plain(d),
                    ) if !shown(d) => {
                        return if stood.is_some() {
                            Step::Lost
                        } else {
                            Step::Wait
                        };
                    }
                    Some(Place::At(d) | Place::Proven(d)) => (d, false),
                    // Something loaded and moved the rest: no need to wait for long.
                    Some(Place::Found(d)) if long || (stood.is_some() && grown.abs() > 2) => {
                        (d, false)
                    }
                    Some(Place::Alike(d) | Place::Unsure(d) | Place::Plain(d)) if long => {
                        (d, false)
                    }
                    Some(Place::Plain(d) | Place::Alike(d)) if again(d) && grown.abs() <= 2 => {
                        (d, true)
                    }
                    // Nothing that both views show: another frame changes nothing.
                    None if stood.is_some() || reported.abs() >= self.height as i64 => {
                        self.broken |= long && reported.abs() < self.height as i64;
                        return Step::Lost;
                    }
                    _ => return Step::Wait,
                };
                // Time tells that the window is not behind. It does not tell where the page grew.
                unproven = grown.abs() > 2
                    && !self.moves(old, &new).iter().any(|by| (by - d).abs() <= 2)
                    && matches!(
                        place,
                        Some(Place::Alike(_) | Place::Unsure(_) | Place::Plain(_))
                    );
                let off = self.off as i64 + d;
                // The page moved by itself, or the window is behind and the report ahead: the
                // rows are in their place, but the report's word alone is worth nothing until a
                // view fits where it says.
                astray = matches!(place, Some(Place::Found(_)));
                if d != reported {
                    // A translucent or repeating backdrop can make a neighbouring
                    // row look brighter even on a settled page. When we correct
                    // a report, require unique matching detail or flag the result.
                    if grown.abs() <= 2 && (d - reported).abs() <= 2 {
                        let votes = self.votes(old, &new, &self.mute(&[]));
                        let support = |by: i64| {
                            votes
                                .get((by + self.height as i64) as usize)
                                .copied()
                                .unwrap_or(0)
                        };
                        unproven |= support(d) < ENOUGH || support(d) <= support(reported);
                    }
                    if (d - reported).abs() > 2 {
                        // The report's parts need not be where this frame shows them, but for
                        // those that stay in their place.
                        new.parts.retain(|p| {
                            let stays =
                                |q: &Part| q.id == p.id && (q.y.start - p.y.start).abs() <= 2;
                            let known = old.covers.iter().any(|c| c.id == p.id);
                            (known || reported.abs() > 2) && old.parts.iter().any(stays)
                        });
                    }
                    // A report a pixel or two behind catches up: the next ones count from
                    // where the first did.
                    if (d - reported).abs() > 2 {
                        base = Some(at - off as f64);
                    }
                }
                if d < 0 || (d == 0 && self.pending.is_empty() && self.doubt.is_none()) {
                    // No row of it is taken: the picture is still from when it was, and the
                    // place of its first row belongs to that length of the page.
                    if old.cells == new.cells || grown.abs() <= 2 {
                        (self.base, self.extent) = (base, extent);
                    }
                    self.broken = astray;
                    let off = off.max(0) as usize;
                    // It may show what loaded, and the picture does not get it from here.
                    if grown.abs() > 2 && self.lacks(off, &new, &self.mute(&old.covers).new) {
                        self.unproven = true;
                    }
                    return Step::Accepted(off);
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
        let guesses;
        (new.covers, guesses) = self.covers(old, &new, d, grown);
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
        new.early = (old.early || grown.abs() > 2)
            && stood != Some(Stood::Long)
            && !self.shows_report(&new, &new.covers);
        let has = self
            .output(self.off)
            .filter(|_| old.renewed && self.doubt.is_none());
        let has = has.as_ref().unwrap_or(old);
        let (mut seam, joins) = if d == 0 && grown.abs() <= 2 {
            (self.seam, 0)
        } else if let Some(seam) = self.seam(has, &new, d, grown) {
            seam
        } else {
            return Step::Lost;
        };
        // Rows that only looked right and lie under this view's bars show nowhere again. They
        // are right if those beside them are.
        if !alike && !self.confirms(old, &new, d) {
            return Step::Lost;
        }
        (self.base, self.extent, self.broken) = (base, extent, astray);
        self.unsettled = false;
        self.unproven |= settle(&mut self.guessed, old, &new, d, grown);
        self.guessed.extend(guesses);
        // The rows this view adds come first: without the memory for them nothing changes.
        let off = self.off + d;
        let (before, end) = (self.rows.len(), (off + self.height).min(self.limit));
        if grown.abs() > 2 {
            self.since = self.since.max(off + joins);
        }
        seam = seam.max(self.since.saturating_sub(off));
        let mut stale = Vec::new();
        if d > 0 && !alike && self.doubt.is_none() {
            let hide = self.bare(old, &new, d);
            // The picture has the rows above the cut and this view those below it: they go on
            // from each other where both show the same just above.
            unproven |= old.renewed && {
                let above = seam.saturating_sub(LINE)..seam;
                let first = 0..LINE.min(self.height - d);
                !self.agree(has, &new, d, if seam > 0 { above } else { first }, &hide)
            };
            // Above that the picture is from before the page changed its length.
            let first = if grown.abs() > 2 { joins } else { 0 };
            let first = first.max(self.since.saturating_sub(off));
            if grown.abs() > 2 && !self.agree(has, &new, d, 0..first, &hide) {
                stale.push(off..off + first);
            }
            // What came since the picture has those rows is taken from this view, if all of it
            // shows here: where the rows above it are the same in both.
            for rows in self.came(has, &new, d, first..seam, &hide) {
                let above = rows.start.saturating_sub(4).max(first)..rows.start;
                let clear = above.len() == 4
                    && above.clone().all(|r| {
                        let c = self.count_row(has, &new, d as i64, r, &hide);
                        c.unlike == 0 && hide[r * self.cells..(r + 1) * self.cells].contains(&false)
                    });
                if clear {
                    seam = rows.start;
                    break;
                }
                // A bar that shows through is not the page's.
                if rows.end * 8 > self.height {
                    stale.push(off + rows.start..off + rows.end);
                }
            }
        }
        if let Some(doubt) = self.doubt {
            seam = seam.min(doubt.saturating_sub(off));
        }
        // What only looks right takes no row from the output that is right.
        let mut from = before;
        if alike {
            seam = seam.max(self.height - d).min(self.height);
            let feet = new.covers.iter().filter(|c| c.lower);
            let feet = feet.map(|c| off + self.wide(&c.was, self.height).start.saturating_sub(d));
            from = feet.min().map_or(from, |foot| foot.min(from));
        }
        let doubted = self.doubt.unwrap_or(from);
        self.doubt = alike.then_some(doubted);
        if !self.append(&pixels[(before - off) * stride..(end - off) * stride]) {
            return Step::Limit;
        }
        let Some(old) = self.last.take() else {
            return Step::Invalid;
        };
        self.unproven |= unproven;
        self.stale.retain(|rows| rows.start < off + seam);
        self.stale.extend(stale);
        self.lay(pixels, (&old, &new), d, seam, before, doubted);
        (self.off, self.seam) = (off, seam);
        self.joined |= d > 0;
        self.track_blank(pixels, &new);
        // The next view is held against the rows that are right, not against this one.
        if self.doubt.is_some()
            && let Some(rows) = self.rows.get(off..off + self.height)
        {
            (new.cells, new.tone) = self.fingerprint(&rows.concat());
        }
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
            if !hide[r * n + k] {
                c.add(*a, *b);
            }
        }
        c
    }

    /// How the views compare at a distance, in every `every`th row; `None` as soon as more
    /// than `most` cells differ.
    fn count(
        &self,
        views: (&View, &View),
        d: i64,
        mute: &Mute,
        every: usize,
        most: u32,
    ) -> Option<Count> {
        let ((old, new), n) = (views, self.cells);
        let mut c = Count::default();
        for r in self.overlap(d).step_by(every) {
            let (now, was) = (r * n, (r as i64 + d) as usize * n);
            for k in 0..n {
                if !mute.new[now + k] && !mute.old[was + k] {
                    c.add(new.cells[now + k], old.cells[was + k]);
                }
            }
            if c.unlike > most {
                return None;
            }
        }
        Some(c)
    }

    /// How far the page moved between two views, for a report that says `reported` and a page
    /// that became `grown` longer; `None` when the pixels fit no place that can be told.
    fn place(&self, old: &View, new: &View, reported: i64, grown: i64) -> Option<Place> {
        let compare = |doubt| {
            if grown.abs() > 2 {
                self.changed(old, new, reported, grown, doubt)
            } else {
                self.compare(old, new, reported, doubt)
            }
        };
        let place = compare(self.doubt);
        // The page changed its length, and the few rows that both views show do not tell how
        // far it moved: no time makes that certain. A step back shows more.
        if grown.abs() > 2
            && let Some(Place::Alike(d) | Place::Unsure(d)) = place
            && self.overlap(d).len() * 4 < self.height
        {
            return None;
        }
        if self.doubt.is_none() || old.cells == new.cells {
            return place;
        }
        // While rows are in doubt a place beside the report's may come from them.
        if let Some(Place::At(d)) = place {
            return Some(if d == reported {
                Place::At(d)
            } else {
                Place::Unsure(d)
            });
        }
        // That takes more than a line or two that fit: those fit at many places.
        let plenty = |d: i64| {
            let bare = self.mute(&[]);
            let c = self.count((old, new), d, &bare, 1, u32::MAX);
            c.is_some_and(|c| c.same >= PLENTY && c.same >= 9 * c.other)
        };
        match compare(None) {
            Some(Place::At(d)) if d > 2 && d == reported && plenty(d) => Some(Place::Proven(d)),
            _ => place,
        }
    }

    /// The same on a page that became `grown` longer. The last view's rows are from before that,
    /// and the report is not: only a stretch of rows that both views show alike joins them.
    fn changed(
        &self,
        old: &View,
        new: &View,
        reported: i64,
        grown: i64,
        doubt: Option<usize>,
    ) -> Option<Place> {
        let (h, n, views) = (self.height as i64, self.cells, (old, new));
        if old.cells == new.cells && new.cells.iter().any(|c| c & 1 == 1) {
            // Something came in or went above the view, and the browser held it in its place. Or
            // nothing of it is in the view.
            let held = reported == 0 || (reported - grown).abs() <= 2;
            return held.then_some(Place::At(0));
        }
        // What says nothing at a distance: what is covered or in doubt, and what stands still.
        let mute = |d: i64| {
            let (covers, _) = self.covers(old, new, d.max(0) as usize, grown);
            let mut mute = self.mute(&covers);
            if self.gap(old, new, &covers, d) {
                return None;
            }
            if let Some(doubt) = doubt {
                mute.old[doubt.saturating_sub(self.off).min(self.height) * n..].fill(true);
            }
            if d != 0 {
                let (still, backdrop) = self.still(views, &mute);
                self.mute_still(views, d, (&still, backdrop), &mut mute);
            }
            self.mute_playing(views, d, &mut mute);
            Some(mute)
        };
        let votes = {
            let bare = self.mute(&[]);
            let mut votes: Vec<(u32, i64)> = (self.votes(old, new, &bare).iter())
                .zip(-h..h)
                .filter(|(votes, _)| **votes >= PLENTY)
                .map(|(votes, d)| (*votes, d))
                .collect();
            votes.sort_unstable_by_key(|(votes, d)| (std::cmp::Reverse(*votes), *d));
            votes.truncate(3);
            votes
        };
        let told = [reported, reported - grown];
        let mut found: Vec<(i64, Range<usize>, Mute)> = Vec::new();
        for way in told.into_iter().chain(votes.iter().map(|v| v.1)) {
            if found.iter().any(|(d, ..)| (d - way).abs() <= 2) {
                continue;
            }
            let near = self.near(way).chain((way == 0).then_some(0));
            let best = near
                .filter_map(|d| {
                    let mute = mute(d)?;
                    let (rows, cells) = self.stretch(views, d, &mute)?;
                    // A bar that no report names stands still as well.
                    let page = d != 0 || told.contains(&0) || rows.len() * 4 >= self.height;
                    page.then_some((cells, d, rows, mute))
                })
                .max_by_key(|(cells, d, ..)| (*cells, std::cmp::Reverse((d - way).abs())));
            found.extend(best.map(|(_, d, rows, mute)| (d, rows, mute)));
        }
        // Rows that repeat fit at more distances than the page moved. The parts tell which.
        let moves = self.moves(old, new);
        let shown = |d: i64| moves.iter().any(|by| (by - d).abs() <= 2);
        if found.iter().any(|(d, ..)| shown(*d)) {
            found.retain(|(d, ..)| shown(*d));
        }
        // Where something came in within the view, what is above it fits at one distance and
        // what is below it at another. The first shows what came in.
        found.sort_by_key(|(_, rows, _)| rows.start);
        let mut perhaps = None;
        for (d, rows, mut mute) in found {
            // The rest of the view says nothing about the place of that stretch.
            mute.new[..rows.start * n].fill(true);
            mute.new[rows.end * n..].fill(true);
            // Nobody told of that place: the window may be behind, and it has to be the only one
            // that fits. A head that stands still speaks for no move at all, whatever is below.
            let place = if told.iter().all(|t| (d - t).abs() > 2) {
                let Some(Place::At(d)) = self.others(views, d, &mute) else {
                    continue;
                };
                Place::Found(d)
            } else if let Some(place) = self.rivals(views, d, &mute) {
                place
            } else {
                continue;
            };
            if let Place::At(_) | Place::Found(_) = place {
                return Some(place);
            }
            perhaps = perhaps.or(Some(place));
        }
        perhaps
    }

    /// How far the parts that both views have moved, each on its own: something that came in
    /// between them moves those above it otherwise than those below. One part alone tells
    /// nothing.
    fn moves(&self, old: &View, new: &View) -> Vec<i64> {
        if old.early {
            return Vec::new();
        }
        let moves: Vec<i64> = (new.parts.iter())
            .filter(|p| !old.covers.iter().any(|c| c.id == p.id))
            .filter_map(|p| {
                let q = old.parts.iter().find(|q| q.id == p.id)?;
                Some(i64::from(q.y.start) - i64::from(p.y.start))
            })
            .filter(|by| by.abs() > 2)
            .collect();
        if moves.len() < 2 { Vec::new() } else { moves }
    }

    /// The longest stretch of rows that fit at a distance and nearly nothing in them that does
    /// not, with its cells, if that is worth the name of agreement. It begins and ends with
    /// rows that say something: next to them may be what no view shows.
    fn stretch(&self, views: (&View, &View), d: i64, mute: &Mute) -> Option<(Range<usize>, u32)> {
        let (n, shared) = (self.cells, self.overlap(d));
        // In a view of a few pixels, or a last row or two, there is not that much.
        let enough = PLENTY.min((shared.len() * n).div_ceil(3).min(n * 2) as u32);
        let mut best: Option<(Range<usize>, u32)> = None;
        let (mut from, mut same, mut lines) = (shared.start, 0, 0);
        for r in shared {
            let c = self.row(views, d, r, mute);
            if c.unlike * 4 > c.same {
                (same, lines) = (0, 0);
                continue;
            }
            if c.same == 0 {
                continue;
            }
            if lines == 0 {
                from = r;
            }
            (same, lines) = (same + c.same, lines + 1);
            if same >= enough
                && lines >= LINES.min(self.height / 8)
                && best.as_ref().is_none_or(|(_, most)| same >= *most)
            {
                best = Some((from..r + 1, same));
            }
        }
        best
    }

    /// Whether what both views show in some rows is the same for the most part, or nearly
    /// nothing.
    fn agree(&self, old: &View, new: &View, d: usize, rows: Range<usize>, hide: &[bool]) -> bool {
        let c = rows.fold(Count::default(), |mut sum, r| {
            let c = self.count_row(old, new, d as i64, r, hide);
            (sum.same, sum.other) = (sum.same + c.same, sum.other + c.other);
            sum
        });
        c.other < PLENTY || c.same > c.other
    }

    /// How a row of the new view compares with the old one at a distance.
    fn row(&self, (old, new): (&View, &View), d: i64, r: usize, mute: &Mute) -> Count {
        let n = self.cells;
        let (now, was) = (r * n, (r as i64 + d) as usize * n);
        let mut c = Count::default();
        for k in (0..n).filter(|k| !mute.new[now + k] && !mute.old[was + k]) {
            c.add(new.cells[now + k], old.cells[was + k]);
        }
        c
    }

    /// Whether the new view agrees with the rows of the picture that only looked right, where
    /// some of them lie under its bars and it can't show them.
    fn confirms(&self, old: &View, new: &View, d: usize) -> bool {
        let Some(doubt) = self.doubt else {
            return true;
        };
        let from = doubt.saturating_sub(self.off + d);
        let mut bars = new.covers.iter().filter(|c| !c.lower);
        if !bars.any(|c| self.wide(&c.y, self.height).end > from && c.y.len() < self.height) {
            return true;
        }
        let mute = self.mute(&new.covers);
        let c = (from..self.height - d).fold(Count::default(), |mut sum, r| {
            let c = self.row((old, new), d as i64, r, &mute);
            (sum.same, sum.other) = (sum.same + c.same, sum.other + c.other);
            sum
        });
        c.other < ENOUGH || c.same >= 9 * c.other
    }

    /// The cells that show the same at the same place in both views, and whether they are a
    /// background that stands still behind the page.
    fn still(
        &self,
        (old, new): (&View, &View),
        mute: &Mute,
    ) -> (HashSet<u64, BuildHasherDefault<Plain>>, bool) {
        let still = new
            .cells
            .iter()
            .zip(&old.cells)
            .filter(|(a, b)| (**a ^ **b) <= 1 && **a & 1 == 1)
            .map(|(a, _)| *a)
            .collect();
        // Behind the page, not a bar or a panel: in many rows and in most columns.
        let (mut rows, mut columns) = (vec![false; self.height], vec![false; self.cells]);
        for (i, (a, b)) in new.cells.iter().zip(&old.cells).enumerate() {
            if (a ^ b) <= 1 && a & 1 == 1 && !mute.new[i] {
                rows[i / self.cells] = true;
                columns[i % self.cells] = true;
            }
        }
        let many = |v: &[bool], share: usize| v.iter().filter(|s| **s).count() * share >= v.len();
        (still, many(&rows, 4) && many(&columns, 2))
    }

    /// What stands still says nothing, wherever else it shows: a background that repeats fits
    /// at its own distances. Where it is no background, a heading that stands at the same
    /// height in two sections still speaks for a distance if it fits that too. And blank paper
    /// stands still in every view: it is mute only within a bar that no report names, else it
    /// says that a text is gone.
    fn mute_still(
        &self,
        (old, new): (&View, &View),
        d: i64,
        (still, backdrop): (&HashSet<u64, BuildHasherDefault<Plain>>, bool),
        mute: &mut Mute,
    ) {
        let bars = if backdrop {
            Vec::new()
        } else {
            self.standing(old, new)
        };
        for (i, (cell, mute)) in new.cells.iter().zip(&mut mute.new).enumerate() {
            let was = usize::try_from(i as i64 + d * self.cells as i64).ok();
            let was = was.filter(|was| *was < old.cells.len());
            *mute |= if backdrop {
                still.contains(&(cell | 1))
            } else {
                let fits = was.is_some_and(|was| (cell ^ old.cells[was]) <= 1);
                let bar = bars[i] || was.is_some_and(|was| bars[was]);
                !fits && (bar || (cell & 1 == 1 && still.contains(cell)))
            };
        }
    }

    /// The cells of what reaches in from the top or the foot of the view and is the same in
    /// both, as far as it shows anything.
    fn standing(&self, old: &View, new: &View) -> Vec<bool> {
        let (h, n) = (self.height, self.cells);
        let mut bars = vec![false; new.cells.len()];
        for k in 0..n {
            let same = |r: &usize| (new.cells[r * n + k] ^ old.cells[r * n + k]) <= 1;
            let shows = |r: &usize| new.cells[r * n + k] & old.cells[r * n + k] & 1 == 1;
            let top = (0..h).take_while(same).filter(shows).last();
            let foot = (0..h).rev().take_while(same).filter(shows).last();
            let rows = (0..top.map_or(0, |r| r + 1)).chain(foot.unwrap_or(h)..h);
            for r in rows {
                bars[r * n + k] = true;
            }
        }
        bars
    }

    /// How far the page moved, as long as it was at the last view. Nothing goes by the rows
    /// from `doubt` on.
    fn compare(
        &self,
        old: &View,
        new: &View,
        reported: i64,
        doubt: Option<usize>,
    ) -> Option<Place> {
        let (h, views) = (self.height as i64, (old, new));
        if reported.abs() >= h + 2 {
            return None;
        }
        if reported == 0 && self.doubt.is_some() && old.cells == new.cells {
            return Some(Place::Alike(0));
        }
        let (covers, _) = self.covers(old, new, reported.max(0) as usize, 0);
        // As good as the old picture under a new report: late, if rows look alike.
        let stands = reported != 0
            && self
                .count(views, 0, &self.mute(&covers), 1, u32::MAX)
                .is_some_and(|c| c.same >= ENOUGH && c.same >= 9 * c.other);
        if self.gap(old, new, &covers, reported) {
            return Some(Place::Gap);
        }
        let mut mute = self.mute(&covers);
        let hide = mute.new.clone();
        // The old picture under a new report: late, unless its rows repeat just so.
        let shows = |(cell, mute): (&u64, &bool)| cell & 1 == 1 && !mute;
        if reported != 0 && old.cells == new.cells && new.cells.iter().zip(&mute.new).any(shows) {
            let c = self.count(views, reported, &mute, 1, u32::MAX)?;
            return (c.other < ENOUGH).then_some(Place::Unsure(reported));
        }
        if let Some(doubt) = doubt {
            let from = doubt.saturating_sub(self.off).min(self.height);
            mute.old[from * self.cells..].fill(true);
        }
        let mut backdrop = false;
        if reported != 0 {
            let (still, behind) = self.still(views, &mute);
            backdrop = behind;
            // Slides of one layout look like that too. There all that both views show fits the
            // report, and not only what stands still.
            if backdrop && self.count(views, reported, &mute, 1, 0).is_some() {
                let shared = self.overlap(reported);
                let own = (shared.start * self.cells..shared.end * self.cells).filter(|&i| {
                    new.cells[i] & 1 == 1 && !mute.new[i] && !still.contains(&new.cells[i])
                });
                backdrop = own.count() < ENOUGH as usize;
            }
            self.mute_still(views, reported, (&still, backdrop), &mut mute);
        }
        let plays = self.mute_playing(views, reported, &mut mute);
        // Seen through the page such a background changes every cell of it a little, and
        // makes some fit where they don't belong: there only the brightness tells.
        let seen = |mute: &Mute| self.alike(old, new, reported, backdrop, mute);
        let through = if backdrop { seen(&mute) } else { None };
        if let Some((d, true)) = through {
            return Some(Place::At(d));
        }
        let mut perhaps = None;
        let mut best: Option<(i64, Count)> = None;
        for d in self.near(reported) {
            let most = best.map_or(u32::MAX, |(_, c)| c.unlike.saturating_sub(1));
            if best.is_none_or(|(_, c)| c.unlike > 0)
                && let Some(c) = self.count(views, d, &mute, 1, most)
            {
                best = Some((d, c));
            }
        }
        // The report is right to a pixel or two; what says otherwise must be plain.
        let best = best.and_then(|(d, c)| {
            let plain = || {
                let (here, there, open) = self.versus(views, d, reported, &mute);
                let rows = self.overlap(d).len().min(self.overlap(reported).len());
                let all = rows * self.cells;
                // A background that repeats has cells that fit beside the page's own place.
                let shade = |d| self.shade(views, d, &mute).0;
                here >= PLENTY.min(all.div_ceil(2) as u32)
                    && (there + open) * 4 <= here
                    && shade(d) * 2 <= shade(reported)
            };
            if d == reported || reported.abs() >= h || plain() {
                return Some((d, c));
            }
            let c = self.count(views, reported, &mute, 1, u32::MAX)?;
            Some((reported, c))
        });
        if let Some((d, c)) = best.filter(|(d, c)| self.sound(views, *d, *c, &mute)) {
            let place = self.rivals(views, d, &mute);
            // A last row or two of the old view, a line of text, or much next to nearly as much
            // that does not fit: such rows look like many others. The first lines of two cards
            // may be the same. There only what shows nowhere else is a proof.
            let lines = (self.overlap(d))
                .filter(|&r| self.row(views, d, r, &mute).same > 0)
                .take(LINE);
            let few = c.same < PLENTY || lines.count() < LINE;
            let beside = c.same < 2 * c.other;
            let shared = self.overlap(d).len();
            let once = || {
                let enough = ENOUGH.min((shared * self.cells).div_ceil(2) as u32);
                self.votes(old, new, &mute)[(d + h) as usize] >= enough
            };
            let little =
                (few && (beside || shared * 16 < self.height)) || ((few || beside) && !once());
            perhaps = match place {
                Some(_) if backdrop => Some(Place::Unsure(reported)),
                Some(_) if little => Some(Place::Unsure(d)),
                Some(Place::At(d)) => return Some(Place::At(d)),
                Some(_) if stands => Some(Place::Unsure(d)),
                place => place,
            };
        }
        if reported.abs() >= h {
            return None;
        }
        // Where much that shows only once fits another distance.
        let votes = self.votes(old, new, &mute);
        let at = |d: i64| votes[(d + h) as usize];
        let elsewhere = (1 - h..h)
            .filter(|d| *d != 0 && (d - reported).abs() > 2)
            .max_by_key(|&d| at(d))
            .filter(|&d| at(d) >= PLENTY && !backdrop);
        // Text on something see-through over a background that stands still is never the
        // same twice, but nearly.
        let bright = if backdrop {
            through
        } else if elsewhere.is_none() {
            seen(&mute)
        } else {
            None
        };
        // It says nothing new where the same pixels were in doubt, or are next to nothing.
        let c = self.count(views, reported, &mute, 1, u32::MAX)?;
        if perhaps.is_none()
            && c.other >= ENOUGH
            && let Some((d, true)) = bright
        {
            return Some(Place::At(d));
        }
        if plays && c.other < ENOUGH && !self.broken && self.shows_report(new, &covers) {
            return Some(Place::At(reported));
        }
        if perhaps.is_some() {
            return perhaps;
        }
        // Nothing to go by, or next to nothing: the report's word, once the window must have
        // caught up with it.
        if c.other < ENOUGH {
            let detail = |i: usize| new.cells[i] & 1 == 1 && !hide[i];
            let shared = self.overlap(reported);
            if !(shared.start * self.cells..shared.end * self.cells).any(detail) {
                return Some(Place::Plain(reported));
            }
            if bright.is_none() {
                return self
                    .rivals(views, reported, &mute)
                    .filter(|p| !matches!(p, Place::At(_)))
                    .or(Some(Place::Unsure(reported)));
            }
        }
        if bright.is_some() {
            return Some(Place::Unsure(reported));
        }
        // The pixels speak against the report. The page moved by itself, and its length does
        // not say how far.
        if self.doubt.is_some() || backdrop {
            return None;
        }
        let d = elsewhere.filter(|d| d.abs() * 4 <= h * 3)?;
        let c = self.count(views, d, &mute, 1, u32::MAX)?;
        // Nor does a background behind the page, whose few cells may agree far off.
        let shade = |d| self.shade(views, d, &mute).0;
        (shade(d) * 4 <= shade(reported)
            && c.same >= 9 * c.other
            && matches!(self.rivals(views, d, &mute), Some(Place::At(_))))
        .then_some(Place::Found(d))
    }

    /// Whether what both views show at a distance is worth the name of agreement: nearly all
    /// of it, or much of it in rows without any difference.
    fn sound(&self, views: (&View, &View), d: i64, c: Count, mute: &Mute) -> bool {
        // In a view of a few pixels, or a last row or two, there is not that much.
        let all = self.overlap(d).len() * self.cells;
        if c.same < ENOUGH.min(all.div_ceil(2) as u32).max(1) {
            return false;
        }
        if c.same >= 9 * c.other {
            return true;
        }
        let (n, mut run, mut lines) = (self.cells, 0, 0);
        self.overlap(d).any(|r| {
            let row = self.row(views, d, r, mute);
            (run, lines) = if row.unlike == 0 {
                (run + row.same, lines + usize::from(row.same > 0))
            } else {
                (0, 0)
            };
            // A narrow view has as much in a line of text as it can. Not one line of many: a
            // list whose pictures all changed has clean lines between them, and its length.
            let enough = PLENTY.min(all.div_ceil(3).min(n * 2) as u32);
            // Nor does a large picture that loaded outweigh the text beside it.
            let much = run * 3 >= c.same + c.other || lines * 6 >= self.overlap(d).len();
            run >= enough && much
        })
    }

    /// Whether rows of the page lay under something in every view so far: under a header now,
    /// and below the last view, or what stood at its foot, before.
    fn gap(&self, old: &View, new: &View, covers: &[Cover], d: i64) -> bool {
        if d <= 2 {
            return false;
        }
        let (h, n) = (self.height, self.cells);
        let end = h.saturating_sub(d as usize);
        let meet = |a: &Range<usize>, b: &Range<usize>| a.start < b.end && b.start < a.end;
        // A bar, not something small that hides a corner, and not a panel beside the page: that
        // has nothing of the page under it. Where rows clear of all parts changed in a panel's
        // columns, the page shows there, and went under it.
        let wide = |c: &Cover| c.x.len() * 4 >= self.width;
        let bar = |c: &&Cover| !c.lower && !c.aside && (wide(c) || c.y.len() * 5 >= h);
        let mute = std::cell::LazyCell::new(|| self.mute(covers));
        let shows = |c: &Cover| {
            let columns = c.x.start.div_ceil(CELL)..c.x.end / CELL;
            (0..h * n)
                .filter(|i| columns.contains(&(i % n)) && !mute.new[*i] && !mute.old[*i])
                .any(|i| (new.cells[i] ^ old.cells[i]) > 1)
        };
        let panel = |c: &Cover| c.y.len() * 2 > h && c.x.len() * 2 < self.width && !shows(c);
        let named = covers.iter().filter(bar).filter(|c| !panel(c)).any(|c| {
            let foot = covers.iter().filter(|b| b.lower && meet(&b.x, &c.x));
            let shown = foot.map(|b| b.was.start.saturating_sub(d as usize)).min();
            // Something narrow hides more than a corner only together with what is below it.
            let below = if wide(c) { end } else { h };
            c.y.end > shown.unwrap_or(below).min(below)
        });
        // Bars that no report names: the rows at the top that stand still.
        let still = (0..h)
            .take_while(|r| {
                let row = r * n..(r + 1) * n;
                let pairs = new.cells[row.clone()].iter().zip(&old.cells[row]);
                pairs.into_iter().all(|(a, b)| (a ^ b) <= 1)
            })
            .filter(|r| new.cells[r * n..(r + 1) * n].iter().any(|c| c & 1 == 1))
            .last();
        named || still.is_some_and(|r| r >= end && r * 2 < h)
    }

    /// The distances a pixel or two around one: rounding at either end.
    fn near(&self, way: i64) -> impl Iterator<Item = i64> + Clone + use<> {
        let h = self.height as i64;
        [0, -1, 1, -2, 2]
            .into_iter()
            .map(move |by| way + by)
            .filter(move |d| d.abs() < h && (*d > 0) == (way > 0))
    }

    /// Whether a distance that fits is the only one, or others fit as well: then the window
    /// may be on its way still. What decides between two is only what the view shows
    /// differently at them, however little that is. `None` when another one fits better.
    fn rivals(&self, views: (&View, &View), d: i64, mute: &Mute) -> Option<Place> {
        if d == 0 && self.doubt.is_none() {
            return Some(Place::At(d));
        }
        self.others(views, d, mute)
    }

    /// The same, for no move at all as well.
    fn others(&self, views: (&View, &View), d: i64, mute: &Mute) -> Option<Place> {
        let every = (self.height / 400).max(1);
        let c = self.count(views, d, mute, every, u32::MAX)?;
        let h = self.height as i64;
        let far = (h * 3 / 4).max(d + h / 8).min(h - 1);
        let few = ENOUGH.min(c.same.div_ceil(4)).max(1);
        let (mut place, mut unsure) = (Place::At(d), false);
        for e in (-h / 2..=far).filter(|e| *e != d) {
            let Some(o) = self.count(views, e, mute, every, c.unlike + 2) else {
                continue;
            };
            if o.same * 4 < c.same {
                continue;
            }
            let (here, there, open) = self.versus(views, d, e, mute);
            if there >= few && there > 2 * here {
                return None;
            }
            unsure |= there + open >= few && there + open > 2 * here;
            // Nor do a few rows that would fit at both count for as much as all the others.
            if here < few && o.unlike <= c.unlike && o.same >= 4 * c.same {
                return None;
            }
            // A window on its way shows no place on the other side of the last view.
            if here >= few || e.signum() * d.signum() < 0 {
                continue;
            }
            place = Place::Alike(d);
            if !self.goes_on(views.1, d, e, mute) {
                return Some(Place::Unsure(d));
            }
        }
        Some(if unsure { Place::Unsure(d) } else { place })
    }

    /// Cells of the new view that fit the old one at the first distance and not at the
    /// second, and the other way round. Where the one that does not fit was something that
    /// only the old view shows, as a message is that went away, that says nothing. Last, those
    /// for the second that may be such: the new view no longer shows where that would be.
    fn versus(&self, (old, new): (&View, &View), d: i64, e: i64, mute: &Mute) -> (u32, u32, u32) {
        let (n, a, b) = (self.cells, self.overlap(d), self.overlap(e));
        let (mut here, mut there, mut open) = (0, 0, 0);
        for r in a.start.max(b.start)..a.end.min(b.end) {
            let row = |d: i64| (r as i64 + d) as usize * n;
            let (at, by) = (row(d), row(e));
            for k in (0..n).filter(|k| !mute.new[r * n + k]) {
                if mute.old[at + k] || mute.old[by + k] {
                    continue;
                }
                let cell = new.cells[r * n + k];
                let fits = |i: usize| (cell ^ old.cells[i + k]) <= 1;
                // Whether what the old view has in a row shows in the new one after `way`:
                // nobody knows above the view. Below it is only what lies on the other side of
                // the last one.
                let shows = |row: i64, way: i64| {
                    let now = usize::try_from(row - way).ok()? * n + k;
                    let was = old.cells[row as usize * n + k];
                    let cell = new.cells.get(now);
                    Some(cell.is_some_and(|c| mute.new[now] || (was ^ c) <= 1))
                };
                match (fits(at), fits(by)) {
                    (true, false) => here += u32::from(shows(r as i64 + e, d) != Some(false)),
                    (false, true) => match shows(r as i64 + d, e) {
                        Some(shown) => there += u32::from(shown),
                        None => open += 1,
                    },
                    _ => {}
                }
            }
        }
        (here, there, open)
    }

    /// Whether the rows that a view adds are the same if the page moved by `d` and if it moved
    /// by `e`, as far as the view shows them at both.
    fn goes_on(&self, new: &View, d: i64, e: i64, mute: &Mute) -> bool {
        let (h, n, by) = (
            self.height as i64,
            self.cells,
            (d - e).unsigned_abs() as usize,
        );
        // The rows that both would add, where the farther of the two shows them.
        let from = (h - d.max(e)).max(0) as usize;
        let rows = from..from + d.min(e).max(0) as usize;
        let differ = rows
            .flat_map(|r| r * n..(r + 1) * n)
            .filter(|&i| !mute.new[i] && !mute.new[i + by * n])
            .filter(|&i| (new.cells[i] ^ new.cells[i + by * n]) > 1);
        differ.take(5).count() < 5
    }

    /// A picture that both views have at the reported distance and that shows something else by
    /// now says nothing about the place. Whether there is one. A view that may be from before
    /// its report had it proves none: what it shows there may be the page's text.
    fn mute_playing(&self, (old, new): (&View, &View), d: i64, mute: &mut Mute) -> bool {
        let (h, n) = (self.height as i32, self.cells);
        let mut found = false;
        for p in new.parts.iter().filter(|p| p.media && !old.early) {
            // One that changed its size has moved what is below it: that says a lot.
            let same = |q: &&Part| {
                q.media
                    && q.id == p.id
                    && (i64::from(q.y.start - p.y.start) - d).abs() <= 1
                    && q.y.len().abs_diff(p.y.len()) <= 1
            };
            if !old.parts.iter().any(|q| same(&q)) {
                continue;
            }
            let x = self.span(p);
            let cells = x.start / CELL..x.end.div_ceil(CELL);
            let (y, shared) = (p.y.start.clamp(0, h) as usize, self.overlap(d));
            let y = y.max(shared.start)..(p.y.end.clamp(0, h) as usize).min(shared.end);
            let mut c = Count::default();
            for (r, k) in y.clone().flat_map(|r| cells.clone().map(move |k| (r, k))) {
                let was = (r as i64 + d) as usize * n + k;
                if !mute.new[r * n + k] && !mute.old[was] {
                    c.add(new.cells[r * n + k], old.cells[was]);
                }
            }
            if c.other > c.same {
                found = true;
                for r in y {
                    mute.new[r * n + cells.start..r * n + cells.end].fill(true);
                }
            }
        }
        found
    }

    /// Whether the frame shows its pictures where its own report has them: then the window is
    /// not behind, whatever the last view showed.
    fn shows_report(&self, new: &View, covers: &[Cover]) -> bool {
        const WIDE: usize = 8;
        let n = self.cells;
        let hide = self.mute(covers).new;
        let (mut right, mut wrong) = (0, 0);
        for p in new.parts.iter().filter(|p| p.media) {
            let x = self.span(p);
            let cells = x.start.div_ceil(CELL)..x.end / CELL;
            if cells.len() < WIDE || covers.iter().any(|c| c.id == p.id) {
                continue;
            }
            for y in [p.y.start, p.y.end] {
                if y < 2 || y + 2 > self.height as i32 || hide[y as usize * n + cells.start] {
                    continue;
                }
                let edge = |r: usize| {
                    let tone = |r: usize, k: usize| new.tone[r * n + k];
                    let steps = cells
                        .clone()
                        .filter(|&k| tone(r, k).abs_diff(tone(r - 1, k)) >= 8);
                    steps.count() * 4 >= cells.len() * 3
                };
                if (y as usize - 1..=y as usize + 1).any(edge) {
                    right += 1;
                } else {
                    wrong += 1;
                }
            }
        }
        right >= 2 && wrong == 0
    }

    /// The distance, the reported one or a pixel or two beside it, at which the two views'
    /// brightness agrees clearly better than at most others, and whether it is the best of all
    /// or others are as good.
    fn alike(
        &self,
        old: &View,
        new: &View,
        d: i64,
        onward: bool,
        mute: &Mute,
    ) -> Option<(i64, bool)> {
        if d.abs() >= self.height as i64 {
            return None;
        }
        let h = self.height as i64;
        let off = |d: i64| self.shade((old, new), d, mute);
        let (here, count, at) = [0, -1, 1, -2, 2]
            .into_iter()
            .map(|by| d + by)
            .filter(|e| e.abs() < h)
            .map(|e| (off(e).0, off(e).1, e))
            .reduce(|way, by| if by.0 * 2 < way.0 { by } else { way })?;
        let rows = self.overlap(at).step_by((self.height / 200).max(1)).len();
        if count < u64::from(PLENTY.min((rows * self.cells).div_ceil(8) as u32)) {
            return None;
        }
        let mut around: Vec<u64> = (-h / 2..=(h * 3 / 4).max(d + h / 8).min(h - 1))
            .filter(|e| (e - d).abs() > 2)
            // A window on its way shows no place on the other side of the last view: what fits
            // there is the background.
            .filter(|e| !onward || e.signum() * d.signum() >= 0)
            .map(off)
            .filter(|(_, cells)| cells * 4 >= count)
            .map(|(off, _)| off)
            .collect();
        around.sort_unstable();
        let best = around.first()?;
        // Others may be a little better where the background shows through: next to how far
        // most are off, that is nothing.
        let median = around[around.len() / 2];
        ((here * 4 <= *best * 5 && here * 3 < median * 2)
            || (here * 12 < median && here <= *best * 3))
            .then_some((at, here * 2 < *best && count >= SHADES))
    }

    /// How far the brightness of two views is apart at a distance, on average and in
    /// thousandths, and of how many cells. Only those that did not stand still say how far
    /// the page moved.
    fn shade(&self, (old, new): (&View, &View), d: i64, mute: &Mute) -> (u64, u64) {
        let (n, every) = (self.cells, (self.height / 200).max(1));
        let (mut sum, mut count) = (0u64, 0u64);
        for i in self
            .overlap(d)
            .step_by(every)
            .flat_map(|r| r * n..(r + 1) * n)
        {
            let was = (i as i64 + d * n as i64) as usize;
            if !mute.new[i] && !mute.old[was] {
                sum += u64::from(new.tone[i].abs_diff(old.tone[was]));
                count += 1;
            }
        }
        (sum * 1000 / count.max(1), count)
    }

    /// For every distance (from `-height`), the cells that both views show exactly once in
    /// their column and that lie that far apart.
    fn votes(&self, old: &View, new: &View, mute: &Mute) -> Vec<u32> {
        const TWICE: u32 = u32::MAX;
        let index = |view: &View, mute: &[bool]| {
            let mut rows: HashMap<u64, u32, BuildHasherDefault<Plain>> = HashMap::default();
            let cells = view.cells.iter().zip(mute).enumerate();
            for (i, (cell, _)) in cells.filter(|(_, (c, mute))| **c & 1 == 1 && !**mute) {
                let key = cell ^ (i % self.cells) as u64;
                rows.entry(key)
                    .and_modify(|r| *r = TWICE)
                    .or_insert((i / self.cells) as u32);
            }
            rows
        };
        let mut votes = vec![0; self.height * 2];
        let was = index(old, &mute.old);
        for (key, now) in index(new, &mute.new) {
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

    /// Whether a part lies beside all others in both views, as one piece of a page does beside
    /// the next. What stands over the page has some of it below.
    fn in_line(&self, old: &View, new: &View, id: u64) -> bool {
        [old, new].into_iter().all(|v| {
            let Some(p) = v.parts.iter().find(|p| p.id == id) else {
                return false;
            };
            let meet = |a: &Range<i32>, b: &Range<i32>| a.start < b.end && b.start < a.end;
            let mut rest = v.parts.iter().filter(|q| q.id != id && meet(&q.x, &p.x));
            rest.clone().next().is_some() && !rest.any(|q| meet(&q.y, &p.y))
        })
    }

    /// Parts that kept their place in the view, or nearly, while the page moved by `d`. And
    /// those of which only a guess says whether they did.
    fn covers(&self, old: &View, new: &View, d: usize, grown: i64) -> (Vec<Cover>, Vec<Guess>) {
        let (w, h) = (self.width as i32, self.height as i32);
        let clip =
            |r: &Range<i32>, end: i32| r.start.clamp(0, end) as usize..r.end.clamp(0, end) as usize;
        let known = |p: &Part| old.covers.iter().any(|c| c.id == p.id);
        let (mut found, mut guesses) = (Vec::new(), Vec::new());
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
                            (a ^ b) <= 1 && a & b & 1 == 1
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
            // One that rose by less than the page has stuck on its way up, or something came
            // in above it and pushed it down with all that is around it. That may also have
            // brought it back to where it was.
            let changed = grown.abs() > 2;
            if rise.abs() > 2 || (changed && !known(p)) {
                let pushed = self.pushed(old, new, (&x, &y), d as i64, rise, changed);
                let pushed = pushed.unwrap_or_else(|| {
                    // As much came in above it as the page moved, or it stands.
                    let guess = changed && rise.abs() <= 2;
                    let in_line = guess && self.in_line(old, new, p.id);
                    if guess {
                        guesses.push(Guess {
                            id: p.id,
                            stands: !in_line,
                        });
                    }
                    in_line || (changed && rise.abs() > 2)
                });
                if pushed {
                    continue;
                }
            }
            let was = clip(&q.y, h);
            let (y, was) = self.painted(old, new, d, (&columns, y, was));
            if y.is_empty() {
                continue;
            }
            found.push(Cover {
                id: p.id,
                x,
                lower: y.start * 2 >= self.height,
                y,
                was,
                seen: stood > moved,
                aside: false,
                ground: None,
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
        if old.covers.iter().any(|c| c.aside) || self.gap(old, new, &found, d as i64) {
            self.columns(old, new, &mut found);
        }
        (found, guesses)
    }

    /// The rows of a part that it paints, here and in the view before. A report gives what lies
    /// in a clipped box past the box's edge, and there the page shows: rows whose detail moved
    /// with the page, up to the first one that stood still.
    fn painted(
        &self,
        old: &View,
        new: &View,
        d: usize,
        (columns, y, was): (&Range<usize>, Range<usize>, Range<usize>),
    ) -> (Range<usize>, Range<usize>) {
        if d <= 2 || y.len() != was.len() || columns.is_empty() {
            return (y, was);
        }
        let shift = was.start as i64 - y.start as i64;
        let n = self.cells;
        // How many cells with detail of a row stood, and how many moved with the page.
        let row = |r: usize| {
            let at = |r: usize| (r < self.height).then(|| &old.cells[r * n..(r + 1) * n]);
            let (then, below) = (at((r as i64 + shift) as usize), at(r + d));
            columns.clone().fold((0, 0), |(stood, moved), k| {
                let a = new.cells[r * n + k];
                let like = |row: Option<&[u64]>| {
                    row.is_some_and(|row| (a ^ row[k]) <= 1 && a & row[k] & 1 == 1)
                };
                (
                    stood + u32::from(like(then)),
                    moved + u32::from(like(below)),
                )
            })
        };
        let edge = |rows: &mut dyn Iterator<Item = usize>| {
            let mut cut = 0;
            for (i, r) in rows.enumerate() {
                match row(r) {
                    (0, moved) if moved > 0 => cut = i + 1,
                    (0, _) => {}
                    _ => break,
                }
            }
            cut
        };
        let foot = edge(&mut y.clone().rev());
        let head = edge(&mut (y.start..y.end - foot));
        (
            y.start + head..y.end - foot,
            was.start + head..was.end - foot,
        )
    }

    /// Columns beside the page in which parts stand still, as cards at its side do, and every
    /// row outside them is one plain ground in both views: nothing that the page shows is under
    /// them. A part of the page that no view would show clear of them says otherwise, and so
    /// does one that was taken for a bar at the foot before. Such a column is one panel, as tall
    /// as the view, and what stands in it is neither header nor footer.
    fn columns(&self, old: &View, new: &View, found: &mut Vec<Cover>) {
        let n = self.cells;
        let cells = |x: &Range<usize>| x.start / CELL..x.end.div_ceil(CELL);
        let within = |a: &Range<usize>, b: &Range<usize>| b.start <= a.start && a.end <= b.end;
        // For every column the ground, or nothing where rows outside the parts differ.
        let mut under = vec![false; n * self.height];
        for c in found.iter() {
            for r in c.y.start.min(c.was.start)..c.y.end.max(c.was.end) {
                let k = cells(&c.x);
                under[r * n + k.start..r * n + k.end].fill(true);
            }
        }
        let plain: Vec<bool> = (0..n)
            .map(|k| {
                let mut clear = (0..self.height).filter(|r| !under[r * n + k]);
                let Some(first) = clear.next() else {
                    return false;
                };
                let ground = new.cells[first * n + k];
                let same = |r: usize| {
                    (new.cells[r * n + k] ^ ground) <= 1 && (old.cells[r * n + k] ^ ground) <= 1
                };
                same(first) && clear.all(same)
            })
            .collect();
        let mut k = 0;
        while k < n {
            let run = plain[k..].iter().take_while(|p| **p).count();
            let columns = k..k + run;
            k += run + 1;
            let inside: Vec<usize> = (0..found.len())
                .filter(|&i| within(&cells(&found[i].x), &columns))
                .collect();
            let start = inside.iter().map(|&i| found[i].x.start).min();
            let end = inside.iter().map(|&i| found[i].x.end).max();
            let Some(x) = start.zip(end).map(|(start, end)| start..end) else {
                continue;
            };
            let at = cells(&x);
            let clear = |r: &usize| at.clone().all(|k| !under[r * n + k]);
            let rows: Vec<usize> = (0..self.height).filter(clear).collect();
            let covered = |y: &Range<i32>| {
                let y = y.start.max(0)..y.end.min(self.height as i32);
                !y.is_empty() && !y.clone().any(|r| clear(&(r as usize)))
            };
            // Of the page, and nowhere to be seen clear of the cards.
            let lost = new.parts.iter().any(|p| {
                let k = self.span(p);
                k.start < x.end
                    && x.start < k.end
                    && !found.iter().any(|c| c.id == p.id)
                    && covered(&p.y)
                    && (old.parts.iter().find(|q| q.id == p.id))
                        .is_none_or(|q| q.y.start != p.y.start && covered(&q.y))
            });
            let foot = |i: &usize| old.covers.iter().any(|c| c.lower && c.id == found[*i].id);
            if rows.len() < LINE || x.len() * 2 >= self.width || lost || inside.iter().any(foot) {
                continue;
            }
            for i in inside {
                (found[i].aside, found[i].lower, found[i].seen) = (true, false, false);
            }
            found.push(Cover {
                // Not an id that a report gives.
                id: u64::MAX - n as u64 - at.start as u64,
                x,
                y: 0..self.height,
                was: 0..self.height,
                lower: false,
                seen: true,
                aside: true,
                ground: rows.last().copied(),
            });
        }
    }

    /// Whether what is around a part, below it or else beside it, rose with the part and not
    /// with the page, or `None` where nothing tells. A page that became longer or shorter has
    /// pushed the part, unless what is around it plainly moved on without it.
    fn pushed(
        &self,
        old: &View,
        new: &View,
        (x, y): (&Range<usize>, &Range<usize>),
        d: i64,
        rise: i64,
        changed: bool,
    ) -> Option<bool> {
        let (h, n) = (self.height, self.cells);
        // Its shadow goes with it.
        let x = self.wide(x, self.width);
        let own = x.start / CELL..x.end.div_ceil(CELL).min(n);
        let below = y.end + self.reach();
        let around = |rows: Range<usize>, inside: bool| {
            let (mut with, mut without) = (0, 0);
            for (r, k) in rows.flat_map(|r| (0..n).map(move |k| (r, k))) {
                if own.contains(&k) != inside {
                    continue;
                }
                let a = new.cells[r * n + k];
                let like = |by: i64| {
                    let b = old.cells.get((r as i64 + by) as usize * n + k);
                    b.is_some_and(|b| (a ^ b) <= 1 && a & b & 1 == 1)
                };
                with += u32::from(like(rise));
                without += u32::from(like(d));
            }
            let plain = if changed { 4 } else { 1 };
            (with.max(without) >= ENOUGH && with != without).then_some(with * plain > without)
        };
        around(below..(below + h / 4).min(h), true).or_else(|| around(y.clone(), false))
    }

    /// Columns beside the page that no report names: everything in them stood still. A part that
    /// one names is no proof of that, neither where it is nor in the page's own rows under it.
    fn sides(&self, old: &View, new: &View, d: usize) -> Vec<Cover> {
        let n = self.cells;
        if d == 0 {
            // A photo can load without another move. There is no shift to
            // distinguish a panel from the page again. Keep the ones proved
            // on the last move, only while every row in them is unchanged.
            return old
                .covers
                .iter()
                .filter(|c| {
                    c.seen
                        && !c.lower
                        && c.y.len() == self.height
                        && !new.covers.iter().any(|a| a.id == c.id)
                })
                .filter(|c| {
                    let span = c.x.start / CELL..c.x.end.div_ceil(CELL);
                    (0..self.height).all(|r| {
                        let at = r * n + span.start..r * n + span.end;
                        old.cells[at.clone()] == new.cells[at]
                    })
                })
                .cloned()
                .collect();
        }
        // Bars at the view's edges are no columns: the seam goes past them. And only where
        // the old view shows the page's own row too, one that stood still is told from one
        // that looks like it: sections as tall as the step all look alike.
        let inner = self.height / 8..(self.height - self.height / 8).min(self.height - d);
        let named = self.mute(&new.covers);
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
                    && !named.new[r * n + k]
                    && !named.old[(r + d) * n + k]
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
                    aside: false,
                    ground: None,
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

    /// The cells of either view that lie under a cover there.
    fn mute(&self, covers: &[Cover]) -> Mute {
        let mut mute = Mute {
            new: vec![false; self.cells * self.height],
            old: vec![false; self.cells * self.height],
        };
        for c in covers {
            let x = self.beside(c);
            let x = x.start / CELL..x.end.div_ceil(CELL);
            for (y, cells) in [(&c.y, &mut mute.new), (&c.was, &mut mute.old)] {
                for r in self.wide(y, self.height) {
                    cells[r * self.cells + x.start..r * self.cells + x.end].fill(true);
                }
            }
        }
        mute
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
    /// after rows that both show alike, and not through anything that differs. With it the first
    /// row of those that join them, where the page changed its length. `None` where no stretch
    /// of rows does: the picture above would be from before that, and the view below from after.
    fn seam(&self, old: &View, new: &View, d: usize, grown: i64) -> Option<(usize, usize)> {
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
        let (mut within, mut joins) = (0..overlap + 1, None);
        // Where nothing at all fits, the brightness has told the place.
        if grown.abs() > 2 && same >= u64::from(ENOUGH) {
            let mut mute = self.mute(&new.covers);
            if let Some(doubt) = self.doubt {
                mute.old[doubt.saturating_sub(self.off).min(self.height) * self.cells..].fill(true);
            }
            self.mute_playing((old, new), d as i64, &mut mute);
            let (rows, _) = self.stretch((old, new), d as i64, &mute)?;
            // Its first rows alone are too little.
            within = rows.start + rows.len().div_ceil(4)..rows.end + 1;
            joins = Some(rows.start);
        }
        let mut above = VecDeque::new();
        let (mut s, mut o) = (0u64, 0u64);
        // Rows with detail in one piece above the seam that agree: below something that came
        // in or went, the page goes on only where they do.
        let mut clean = 0;
        let mut best = (
            u64::MAX,
            within.start.max((overlap / 2).min(within.end - 1)),
        );
        for r in 0..=overlap {
            // Where the page's content moved by itself, nothing below that place agrees: a
            // seam there would drop rows or show them twice.
            if within.contains(&r)
                && (same == 0
                    || above.is_empty()
                    || (s > 0 && s * (same + other) * 2 >= same * (s + o)))
            {
                let cut = |r: Option<usize>| {
                    r.and_then(|r| rows.get(r))
                        .map_or(0, |c| u64::from(c.unlike.min(20)))
                };
                let far = r.abs_diff(overlap / 2) as u64;
                let short = ABOVE.min(overlap / 2).saturating_sub(clean) as u64;
                let cost = far + 20 * (cut(r.checked_sub(1)) + cut(Some(r))) + 60 * short;
                if cost < best.0 {
                    best = (cost, r);
                }
            }
            match rows.get(r) {
                Some(c) if c.unlike > c.same => clean = 0,
                Some(c) if c.same > 0 => clean += 1,
                _ => {}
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
        Some((best.1, joins.unwrap_or(best.1)))
    }

    /// Lays the new view over the output from its row `seam` down. The rows from `before`
    /// on are its own already, those from `doubted` on it shows better. But what lies under its
    /// own bars it does not show, and the output keeps what it has there.
    fn lay(
        &mut self,
        pixels: &[u8],
        (old, new): (&View, &View),
        d: usize,
        seam: usize,
        before: usize,
        doubted: usize,
    ) {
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
        let mut pictures: Vec<(Range<usize>, Range<usize>)> = Vec::new();
        let mut take: Vec<(Range<usize>, Range<usize>)> = Vec::new();
        for c in &new.covers {
            let (x, y) = (self.beside(c), self.wide(&c.y, self.height));
            let under = shifted(c);
            if !c.lower || (y.end <= overlap && !meet(&y, &under)) {
                keep.push((x.clone(), y.clone()));
            }
            if c.lower {
                // Down to the part itself: its shadow in this view is the last one.
                take.push((x, under.start..under.end.min(c.y.start)));
            }
        }
        // Gone from the view, and never seen to move with the page: it floated there. Near
        // the top it may as well lie under a bar now.
        let top = (d + self.height / 8) as i32;
        let gone = |q: &&Part| q.y.start >= top && !old.own.contains(&q.id);
        for q in old
            .parts
            .iter()
            .filter(gone)
            .filter(|_| self.doubt.is_none())
        {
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
            if self.doubt.is_some() || new.covers.iter().any(|c| c.id == p.id) {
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
            } else if p.y.start < seam as i32
                && !old.early
                && q.is_some_and(|q| whole(&q.y, &old.covers))
            {
                pictures.push((x, seam..end));
            }
        }
        let bars: Vec<_> = (new.covers.iter())
            .filter(|c| !c.lower && c.y.len() * 2 <= self.height)
            .map(|c| (c.x.clone(), c.y.clone()))
            .collect();
        // Rows from before something came or went are not where the view has them.
        let since = self.since.saturating_sub(off);
        for (_, y) in &mut take {
            y.start = y.start.max(since);
        }
        take.retain(|(_, y)| !y.is_empty());
        let mut kept = Vec::new();
        for r in seam..before.saturating_sub(off).min(self.height) {
            let row = &mut self.rows[off + r];
            kept.clear();
            // At a fractional scale a view's last row is a mixture with what is below it.
            let whole = off + r + 1 < before;
            let better = pictures.iter().filter(|_| whole && off + r < doubted);
            let keep = keep
                .iter()
                .filter(|(_, y)| whole || (d == 0 && y.len() == self.height))
                .chain(better);
            for (x, _) in keep.filter(|(_, y)| y.contains(&r)) {
                kept.push((x.start * 4, row[x.start * 4..x.end * 4].to_vec()));
            }
            row.copy_from_slice(&pixels[r * stride..(r + 1) * stride]);
            for (x, was) in &kept {
                row[*x..x + was.len()].copy_from_slice(was);
            }
        }
        for (x, y) in &take {
            for r in y.clone() {
                let Some(row) = self.rows.get_mut(off + r) else {
                    continue;
                };
                // Under a bar the new view shows no page to take.
                kept.clear();
                for (b, _) in bars.iter().filter(|(b, y)| y.contains(&r) && meet(b, x)) {
                    kept.push((b.start * 4, row[b.start * 4..b.end * 4].to_vec()));
                }
                let from = r * stride;
                row[x.start * 4..x.end * 4]
                    .copy_from_slice(&pixels[from + x.start * 4..from + x.end * 4]);
                for (x, was) in &kept {
                    row[*x..x + was.len()].copy_from_slice(was);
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
            let from = c.ground.unwrap_or(from);
            // The view's last row was not kept.
            let below = c.y.start.max(overlap.saturating_sub(1))..c.y.end;
            // A bar in that place is no panel.
            let panel = c.y.len() * 2 > self.height;
            let over = |(x, y): &&(Range<usize>, Range<usize>)| meet(x, &c.x) && meet(y, &c.y);
            let taken = take.iter().filter(over).filter(|_| panel);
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

/// Settles what was guessed about parts, as far as this view tells: whether they stand or
/// move. Whether one of the guesses was wrong.
fn settle(guessed: &mut Vec<Guess>, old: &View, new: &View, d: usize, grown: i64) -> bool {
    if d <= 4 || grown.abs() > 2 {
        return false;
    }
    let mut wrong = false;
    guessed.retain(|g| {
        let at = |v: &View| v.parts.iter().find(|p| p.id == g.id).map(|p| p.y.start);
        let Some(rise) = at(old).zip(at(new)).map(|(was, now)| was - now) else {
            return true;
        };
        let (stood, moved) = (rise.abs() <= 1, (rise - d as i32).abs() <= 1);
        wrong |= if g.stands { moved } else { stood };
        !stood && !moved
    });
    wrong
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
#[cfg(test)]
mod tests_doubt;
#[cfg(test)]
mod tests_panels;
#[cfg(test)]
mod tests_renew;
