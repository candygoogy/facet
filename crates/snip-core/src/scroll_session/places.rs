//! Which pictures floated over the page.
//!
//! A step can be longer than half a view: the user's own, or one large notch of Facet's. A
//! picture whose place has left the view by the next join was then seen once only, and the
//! frames cannot tell one of the page's own, which scrolled out, from one that floated over
//! the page and is gone: that one would stay in the picture, over rows nothing ever showed.
//! The page's reports can tell, those read while the page moves too: its own pictures keep
//! their place on the page. Only what a report shows counts against a picture. One that no
//! report settles is taken for the page's own: a list that drops its rows as they leave the
//! view looks just like that.

use std::collections::HashMap;

use snip_stitch::{Guide, Part};

/// How far the page must have moved for a picture that kept its place to be the page's own,
/// physical pixels. Below it a picture that stays in the view cannot be told apart.
const MOVED: f64 = 2.0;
/// How many rows of a picture's place must be in the view for a report without it to count.
const IN_VIEW: i32 = 4;

/// Whether two reports, each at its position, show one place on the page, to a pixel of
/// rounding: the top of the same picture, or the same box. A list may give a row it had
/// dropped a new identity.
fn same_place((at, a): (f64, &Part), (now, b): (f64, &Part)) -> bool {
    let place = |at: f64, p: &Part| at + f64::from(p.y.start);
    (a.id == b.id || (a.x == b.x && a.y.len() == b.y.len()))
        && (place(at, a) - place(now, b)).abs() <= 1.0
}

/// A picture of the last joined view that nothing has shown to be the page's own yet.
struct Open {
    /// That view's position.
    at: f64,
    part: Part,
    /// A report since showed it standing still over a moving page, or gone while its place
    /// was still in the view.
    floats: bool,
}

/// What the reports of a run say about its pictures.
#[derive(Default)]
pub(super) struct Places {
    /// Every picture with the position it was first reported at its place from, and whether
    /// a report from elsewhere has shown it there too: then it moves with the page.
    kept: HashMap<u64, (f64, Part, bool)>,
    open: Vec<Open>,
    /// The view's height.
    height: i32,
}

impl Places {
    /// Whether a report on the way could still settle something.
    pub(super) fn in_doubt(&self) -> bool {
        self.open.iter().any(|o| !o.floats)
    }

    /// The pictures of one report at `position`; `whole` when it left nothing out.
    pub(super) fn note(&mut self, position: f64, pictures: &[Part], whole: bool) {
        for p in pictures {
            let (from, first, own) = self
                .kept
                .entry(p.id)
                .or_insert_with(|| (position, p.clone(), false));
            if !same_place((*from, first), (position, p)) {
                (*from, *first, *own) = (position, p.clone(), false);
            } else if (*from - position).abs() >= MOVED {
                *own = true;
            }
        }
        let height = self.height;
        self.open.retain_mut(|o| {
            let moved = position - o.at;
            let far = moved.abs() >= MOVED;
            let here = |p| same_place((o.at, &o.part), (position, p));
            if pictures.iter().any(here) {
                return !far;
            }
            let by = moved.round() as i32;
            o.floats |= match pictures.iter().find(|p| p.id == o.part.id) {
                Some(p) => far && p.y.start == o.part.y.start,
                None => {
                    whole && o.part.y.end - by >= IN_VIEW && o.part.y.start - by <= height - IN_VIEW
                }
            };
            true
        });
    }

    /// `view` was joined, `height` rows tall. In the `first` view a picture in the upper half
    /// may float: the stitcher keeps it there once, as it does with one that stays.
    pub(super) fn joined(&mut self, view: &Guide, height: u32, first: bool) {
        self.kept
            .retain(|id, _| view.parts.iter().any(|p| p.id == *id));
        self.open.clear();
        self.height = height as i32;
        for p in view.parts.iter().filter(|p| p.media) {
            let own = self.kept.get(&p.id).is_some_and(|(from, first, own)| {
                *own && same_place((*from, first), (view.position, p))
            });
            if !own && !(first && p.y.start < self.height / 2) {
                self.open.push(Open {
                    at: view.position,
                    part: p.clone(),
                    floats: false,
                });
            }
        }
    }

    /// Whether a picture of the last joined view `old` floated over the page, now that `view`
    /// is to be joined and its place is out of it or under a bar at its top, where the
    /// stitcher cannot see it any more.
    pub(super) fn floated(&self, old: &Guide, view: &Guide) -> bool {
        let pinned = |p: &&Part| {
            p.y.start <= 0
                && p.y.end <= self.height / 2
                && old.parts.iter().any(|q| q.id == p.id && q.y == p.y)
        };
        let bars: Vec<_> = view.parts.iter().filter(pinned).collect();
        let moved = (view.position - old.position).round() as i32;
        self.open.iter().filter(|o| o.floats).any(|o| {
            let p = &o.part;
            let under = |b: &&Part| {
                p.y.end - moved <= b.y.end && b.x.start <= p.x.start && p.x.end <= b.x.end
            };
            (p.y.end <= moved || bars.iter().any(under)) && !view.parts.iter().any(|q| q.id == p.id)
        })
    }
}
