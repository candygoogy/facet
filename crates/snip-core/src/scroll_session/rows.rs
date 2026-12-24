//! Which parts of a view were already in the last joined one.
//!
//! The stitcher knows a part by its identity. A long list drops its rows as they leave the
//! view and builds them again when the user turns back, under new identities; or it uses the
//! elements of a row that left for one that comes. Then the stitcher waits for a part that
//! never returns, or sees one where it cannot be, and the place stays lost however far the
//! user turns back.

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};

use snip_stitch::{Guide, Part};

/// Gives a part of the view `new` the identity it had in the last joined view `old`, when the
/// app gave it another: the same box at the same place on the page, showing the same in both
/// frames, and no second part that could be it. An identity found more than a view's height
/// away on the page, and not at its old place in the view as a bar would be, stands for
/// another row now and becomes a new one. Everything else is left for the stitcher to judge.
pub(super) fn keep_identities(old: (&Guide, &[u8]), new: (&mut Guide, &[u8]), width: u32) {
    let ((old, was), (new, now)) = (old, new);
    let stride = width as usize * 4;
    let height = (now.len() / stride) as i32;
    let by = (new.position - old.position).round() as i32;
    let known: HashMap<u64, &Part> = old.parts.iter().map(|p| (p.id, p)).collect();
    let moved = |p: &Part, q: &Part| p.y.start + by - q.y.start;
    let (strange, stays): (Vec<usize>, Vec<usize>) = (0..new.parts.len()).partition(|&i| {
        let p = &new.parts[i];
        let q = known.get(&p.id);
        q.is_none_or(|q| moved(p, q).abs() > height && p.y.start != q.y.start)
    });
    let stays: HashSet<u64> = stays.into_iter().map(|i| new.parts[i].id).collect();
    let left = old.parts.iter().filter(|q| !stays.contains(&q.id));
    let left: Vec<&Part> = left.collect();
    let same_box = |p: &Part, q: &Part| (p.media, &p.x, p.y.len()) == (q.media, &q.x, q.y.len());
    let shows_the_same = |p: &Part| {
        let [x, end] = [p.x.start, p.x.end].map(|x| x.clamp(0, width as i32) as usize * 4);
        let mut rows = p.y.start.max(0).max(-by)..p.y.end.min(height).min(height - by);
        let same = |y: i32| {
            let (a, b) = (y as usize * stride, (y + by) as usize * stride);
            now[a + x..a + end] == was[b + x..b + end]
        };
        x < end && !rows.is_empty() && rows.all(same)
    };
    let named: Vec<(usize, u64)> = strange
        .iter()
        .filter_map(|&i| {
            let p = &new.parts[i];
            let mut before = left.iter().filter(|q| same_box(p, q) && moved(p, q) == 0);
            let one = before.next().filter(|_| before.next().is_none());
            let twin = |&&j: &&usize| same_box(p, &new.parts[j]) && p.y == new.parts[j].y;
            let alone = strange.iter().filter(twin).count() == 1;
            let same = one.filter(|_| alone && shows_the_same(p)).map(|q| q.id);
            let own = known.contains_key(&p.id).then(|| {
                let mut other = DefaultHasher::new();
                (p.id, p.y.start + new.position.round() as i32).hash(&mut other);
                other.finish()
            });
            Some((i, same.or(own)?))
        })
        .collect();
    for (i, id) in named {
        new.parts[i].id = id;
    }
}
