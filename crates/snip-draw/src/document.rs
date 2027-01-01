//! A drawing: the objects back to front, an optional crop, and the undo history.

use snip_geometry::{Rect, RectF, Size};

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use crate::frame::Frame;
use crate::history::{History, Step};
use crate::hit::{bounds, covered_by};
use crate::object::{Object, ObjectId};
use snip_geometry::frame::Layout;

/// An object with its stamp: a number no other object content ever had in this process
/// ([`Document::stamped`]). Undo and redo move the pair, so a stamp always names the same
/// content, also in a copy of the document.
#[derive(Debug, Clone)]
pub(crate) struct Stamped {
    pub(crate) object: Object,
    stamp: u64,
    /// Bounds of a long stroke's points, before width and hit tolerance. Filled only
    /// when hit-tested and moved with the immutable object through undo and redo.
    pub(crate) point_bounds: OnceLock<RectF>,
}

/// The next stamp, process-wide.
static NEXT_STAMP: AtomicU64 = AtomicU64::new(1);

fn stamp(mut o: Object) -> Stamped {
    // A draft's caret belongs to the preview, never to the drawing or its history.
    if let Object::Text(text) = &mut o {
        text.caret = None;
        text.caret_trailing = false;
        text.feedback = Default::default();
        text.selection = None;
        text.handle_scale = 0.;
    }
    Stamped {
        object: o,
        stamp: NEXT_STAMP.fetch_add(1, Ordering::Relaxed),
        point_bounds: OnceLock::new(),
    }
}

/// How an output gets its pixels from the source picture and the current drawing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PictureChange {
    /// Share the complete source, including for a save of the original capture.
    Original,
    /// Copy the selected rectangle without painting.
    Crop,
    /// Paint the drawing, within the crop if there is one.
    Paint,
}

/// A drawing over a picture of `canvas` pixels.
#[derive(Debug, Clone)]
pub struct Document {
    canvas: Size,
    capture_scale: u32,
    /// Back to front.
    objects: Vec<(ObjectId, Stamped)>,
    /// Creation order allows binary search until the first layer move.
    ordered_by_id: bool,
    crop: Option<Rect>,
    frame: Option<Arc<Frame>>,
    spotlight: Option<Arc<crate::spotlight::Spotlight>>,
    next_id: u64,
    history: History,
}

impl Document {
    /// An empty drawing over a picture of `canvas` pixels.
    pub fn new(canvas: Size) -> Document {
        Document {
            canvas,
            capture_scale: 100,
            objects: Vec::new(),
            ordered_by_id: true,
            crop: None,
            frame: None,
            spotlight: None,
            next_id: 1,
            history: History::new(),
        }
    }

    /// The picture's size.
    pub fn canvas(&self) -> Size {
        self.canvas
    }

    /// Record the source monitor once. Zoom and editor DPI changes leave it alone.
    pub fn set_capture_scale(&mut self, percent: u32) {
        self.capture_scale = percent;
    }

    /// Spotlight rounds only the painted aperture, in picture pixels.
    pub fn light_radius(&self) -> f32 {
        self.capture_scale as f32 * 0.04
    }

    /// Whether a pixel inside the crop must be sampled from the painted
    /// foreground. Frame itself surrounds that picture.
    pub fn paints_foreground(&self) -> bool {
        self.spotlight.is_some() || !self.objects.is_empty()
    }

    /// Saving keeps the marks editable. Conversely, erasing the last one may
    /// restore the source at a new revision. Check the visible edits themselves.
    pub fn picture_change(&self) -> PictureChange {
        if self.frame.is_some() || self.paints_foreground() {
            PictureChange::Paint
        } else if self.crop.is_some() {
            PictureChange::Crop
        } else {
            PictureChange::Original
        }
    }

    /// A snapshot for painting, with the same object order, stamps and crop. The
    /// editor keeps its undo and redo stacks, including any erased strokes. The
    /// snapshot starts with no editing history of its own.
    pub fn copy_for_painting(&self) -> Document {
        Document {
            canvas: self.canvas,
            capture_scale: self.capture_scale,
            objects: self.objects.clone(),
            ordered_by_id: self.ordered_by_id,
            crop: self.crop,
            frame: self.frame.clone(),
            spotlight: self.spotlight.clone(),
            next_id: self.next_id,
            history: History::new(),
        }
    }

    /// Repaint filters that can sample changed source pixels, including
    /// a black box drawn in front of them. A later filter can read the
    /// result of an earlier one. Spotlight reads the original separately.
    pub fn filter_damage(&self, area: RectF) -> RectF {
        let through = covered_by(self.objects().map(|(_, o)| o), area);
        if self.spotlight().is_some_and(|s| s.blur > 0) {
            through.union(&area.grow(64.))
        } else {
            through
        }
    }

    /// The objects, back to front.
    pub fn objects(&self) -> impl DoubleEndedIterator<Item = (ObjectId, &Object)> {
        self.objects.iter().map(|(id, s)| (*id, &s.object))
    }

    /// Paint order can differ from creation order after a layer move.
    pub(crate) fn above(&self, id: ObjectId) -> impl Iterator<Item = &Object> {
        let start = self.index_of(id).map_or(self.objects.len(), |i| i + 1);
        self.objects[start..].iter().map(|(_, s)| &s.object)
    }

    pub(crate) fn for_hit_test(&self) -> impl DoubleEndedIterator<Item = (ObjectId, &Stamped)> {
        self.objects.iter().map(|(id, s)| (*id, s))
    }

    /// The objects, back to front, each with its stamp: a number that names that object's
    /// content for the rest of the process (a change gives it a new one), so painters can
    /// keep what they work out from it.
    pub fn stamped(&self) -> impl DoubleEndedIterator<Item = (ObjectId, u64, &Object)> {
        self.objects.iter().map(|(id, s)| (*id, s.stamp, &s.object))
    }

    /// The object with this id, if it is in the drawing.
    pub fn get(&self, id: ObjectId) -> Option<&Object> {
        self.index_of(id).map(|i| &self.objects[i].1.object)
    }

    /// Adds `o` in front of the others. One undo step.
    pub fn add(&mut self, o: Object) -> ObjectId {
        let id = ObjectId(self.next_id);
        self.next_id += 1;
        let index = self.objects.len();
        self.objects.push((id, stamp(o)));
        self.history.push(Step::Presence {
            index,
            id,
            held: None,
        });
        id
    }

    /// Removes the object. One undo step if it was there.
    pub fn remove(&mut self, id: ObjectId) -> bool {
        let Some(index) = self.index_of(id) else {
            return false;
        };
        let (_, object) = self.objects.remove(index);
        self.history.push(Step::Presence {
            index,
            id,
            held: Some(object),
        });
        true
    }

    /// Adds `objects` in front of the others, in order. One undo step for all of them, none
    /// when there are none. Their ids, in the same order.
    pub fn add_many(&mut self, objects: impl IntoIterator<Item = Object>) -> Vec<ObjectId> {
        let objects = objects.into_iter();
        // A text selection already knows its line count. Keep just that
        // much room for the group for as long as it is in the history.
        let (low, high) = objects.size_hint();
        let count = if high == Some(low) { low } else { 0 };
        let mut ids = Vec::with_capacity(count);
        let mut steps = Vec::with_capacity(count);
        for o in objects {
            let id = ObjectId(self.next_id);
            self.next_id += 1;
            steps.push(Step::Presence {
                index: self.objects.len(),
                id,
                held: None,
            });
            self.objects.push((id, stamp(o)));
            ids.push(id);
        }
        if !steps.is_empty() {
            self.history.push(Step::Group(steps));
        }
        ids
    }

    /// Removes the objects of `ids` that are in the drawing. One undo step for all of them,
    /// none when none was there. How many went.
    pub fn remove_many(&mut self, ids: &[ObjectId]) -> usize {
        let mut steps = Vec::new();
        for &id in ids {
            let Some(index) = self.index_of(id) else {
                continue;
            };
            let (_, object) = self.objects.remove(index);
            steps.push(Step::Presence {
                index,
                id,
                held: Some(object),
            });
        }
        let removed = steps.len();
        if removed > 0 {
            self.history.push(Step::Group(steps));
        }
        removed
    }

    /// Index of the rear member of the pair that would swap.
    fn swap_index(&self, id: ObjectId, forward: bool) -> Option<usize> {
        let i = self.index_of(id)?;
        if forward {
            (i + 1 < self.objects.len()).then_some(i)
        } else {
            i.checked_sub(1)
        }
    }

    /// Whether this layer has a neighbour in the requested direction.
    pub fn can_reorder(&self, id: ObjectId, forward: bool) -> bool {
        self.swap_index(id, forward).is_some()
    }

    /// Bring one layer forward or send it backward without changing either
    /// object's ID, contents or paint stamp. One undo step on success.
    pub fn reorder(&mut self, id: ObjectId, forward: bool) -> bool {
        let Some(back) = self.swap_index(id, forward) else {
            return false;
        };
        let mut step = Step::Reorder {
            back,
            ordered: false,
        };
        self.toggle(&mut step, &mut |_| {});
        self.history.push(step);
        true
    }

    /// Puts `o` in the object's place (move, resize, restyle). One undo step if it was there.
    pub fn replace(&mut self, id: ObjectId, o: Object) -> bool {
        let Some(index) = self.index_of(id) else {
            return false;
        };
        let other = std::mem::replace(&mut self.objects[index].1, stamp(o));
        self.history.push(Step::Replace { index, other });
        true
    }

    /// As [`Document::replace`], but when the last step replaced this same object and
    /// nothing was undone since, `o` takes the place of that step's result, with no step
    /// of its own: a restyle dragged along a slider is one undo step.
    pub fn replace_again(&mut self, id: ObjectId, o: Object) -> bool {
        let Some(index) = self.index_of(id) else {
            return false;
        };
        if self
            .history
            .amend(|step| matches!(step, Step::Replace { index: i, .. } if *i == index))
        {
            self.objects[index].1 = stamp(o);
            true
        } else {
            self.replace(id, o)
        }
    }

    /// Removes every object ("Erase all"). One undo step; `false` if already empty.
    pub fn clear(&mut self) -> bool {
        if self.objects.is_empty() {
            return false;
        }
        let held = std::mem::take(&mut self.objects);
        self.history.push(Step::Clear { held });
        true
    }

    /// The crop, in picture pixels.
    pub fn crop(&self) -> Option<Rect> {
        self.crop
    }

    /// Dimming is presentation only. It never obscures words for Scan text.
    pub fn spotlight(&self) -> Option<&crate::spotlight::Spotlight> {
        self.spotlight.as_deref()
    }

    /// The editor amends only within one continuous slider gesture.
    pub fn set_spotlight(&mut self, next: crate::spotlight::Spotlight, amend: bool) -> bool {
        if next.lights.len() > 3
            || !(20..=90).contains(&next.dim)
            || next.blur > 100
            || next
                .lights
                .iter()
                .any(|l| self.source(None).intersect(&l.rect) != Some(l.rect))
        {
            return false;
        }
        let next = (!next.lights.is_empty()).then_some(next);
        if next.as_ref() == self.spotlight() {
            return false;
        }
        let other = std::mem::replace(&mut self.spotlight, next.map(Arc::new));
        if !amend
            || !self
                .history
                .amend(|step| matches!(step, Step::Spotlight(_)))
        {
            self.history.push(Step::Spotlight(other));
        }
        true
    }

    /// The frame for this revision, if enabled. A painting copy shares its
    /// immutable wallpaper even if the desktop changes later.
    pub fn frame(&self) -> Option<&Frame> {
        self.frame.as_deref()
    }

    fn source(&self, crop: Option<Rect>) -> Rect {
        crop.unwrap_or(Rect {
            left: 0,
            top: 0,
            right: self.canvas.w as i32,
            bottom: self.canvas.h as i32,
        })
    }

    /// The outer sheet and inset of the visible source.
    pub fn frame_layout(&self) -> Option<Layout> {
        Layout::new(self.source(self.crop), self.frame()?.shape)
    }

    /// One undo step from enabling through the last uninterrupted adjustment.
    /// A rejected shape leaves both the previous picture and its history intact.
    pub fn set_frame(&mut self, next: Option<Frame>) -> bool {
        if next.as_ref() == self.frame()
            || next
                .as_ref()
                .is_some_and(|f| Layout::new(self.source(self.crop), f.shape).is_none())
        {
            return false;
        }
        let open = next.is_some();
        let other = std::mem::replace(&mut self.frame, next.map(Arc::new));
        if !open
            || !self
                .history
                .amend(|step| matches!(step, Step::Frame { open: true, .. }))
        {
            self.history.push(Step::Frame { other, open });
        }
        true
    }

    /// Finish an adjustment group when taking a save snapshot, before the
    /// asynchronous write can race a further change.
    pub fn finish_frame(&mut self) {
        self.history.finish_frame();
    }

    /// Sets or removes the crop. One undo step if it changed.
    pub fn set_crop(&mut self, r: Option<Rect>) -> bool {
        if r == self.crop
            || self
                .frame()
                .is_some_and(|f| Layout::new(self.source(r), f.shape).is_none())
        {
            return false;
        }
        let other = std::mem::replace(&mut self.crop, r);
        self.history.push(Step::Crop { other });
        true
    }

    /// Undoes the last step.
    pub fn undo(&mut self) -> bool {
        self.undo_onto(&mut |_| {})
    }

    /// [`Document::undo`], reporting each area to repaint as it is found.
    pub(crate) fn undo_onto(&mut self, changed: &mut dyn FnMut(RectF)) -> bool {
        let Some(mut step) = self.history.done.pop() else {
            return false;
        };
        self.toggle(&mut step.0, changed);
        self.history.undone.push(step);
        true
    }

    /// Redoes the last undone step.
    pub fn redo(&mut self) -> bool {
        self.redo_onto(&mut |_| {})
    }

    /// [`Document::redo`], reporting each area to repaint as it is found.
    pub(crate) fn redo_onto(&mut self, changed: &mut dyn FnMut(RectF)) -> bool {
        let Some(mut step) = self.history.undone.pop() else {
            return false;
        };
        self.toggle(&mut step.0, changed);
        self.history.done.push(step);
        true
    }

    /// Whether there is a step to undo.
    pub fn can_undo(&self) -> bool {
        !self.history.done.is_empty()
    }

    /// Whether there is a step to redo.
    pub fn can_redo(&self) -> bool {
        !self.history.undone.is_empty()
    }

    /// Whether the drawing differs from what was last saved (or from empty).
    pub fn is_modified(&self) -> bool {
        self.history.is_modified()
    }

    /// Records the current state as saved.
    pub fn mark_saved(&mut self) {
        self.mark_saved_revision(Some(self.revision()));
    }

    /// Identifies this state across undo and redo, including while a save runs.
    pub fn revision(&self) -> u64 {
        self.history.revision()
    }

    /// Records the revision taken by a successful save, or `None` if a worker
    /// ended without saying which drawing is in the file.
    pub fn mark_saved_revision(&mut self, revision: Option<u64>) {
        self.history.mark_saved(revision);
    }

    fn index_of(&self, id: ObjectId) -> Option<usize> {
        if self.ordered_by_id {
            self.objects.binary_search_by_key(&id, |(i, _)| *i).ok()
        } else {
            self.objects.iter().position(|(i, _)| *i == id)
        }
    }

    /// `area` where the objects from `front` on lie over it: with the blurs among them that
    /// show it.
    fn seen_through(&self, front: usize, area: RectF) -> RectF {
        covered_by(self.objects[front..].iter().map(|(_, s)| &s.object), area)
    }

    /// Swaps what the step holds with what the document holds, reporting the areas
    /// that paint differently in the same order as the swaps.
    fn toggle(&mut self, step: &mut Step, changed: &mut dyn FnMut(RectF)) {
        match step {
            Step::Presence { index, id, held } => match held.take() {
                Some(object) => {
                    let area = bounds(&object.object);
                    self.objects.insert(*index, (*id, object));
                    changed(self.seen_through(*index + 1, area));
                }
                None => {
                    let object = self.objects.remove(*index).1;
                    changed(self.seen_through(*index, bounds(&object.object)));
                    *held = Some(object);
                }
            },
            Step::Replace { index, other } => {
                let now = &mut self.objects[*index].1;
                let both = bounds(&now.object).union(&bounds(&other.object));
                std::mem::swap(now, other);
                changed(self.seen_through(*index + 1, both));
            }
            Step::Reorder { back, ordered } => {
                self.objects.swap(*back, *back + 1);
                std::mem::swap(&mut self.ordered_by_id, ordered);
                let [a, b] = [*back, *back + 1].map(|i| bounds(&self.objects[i].1.object));
                changed(self.seen_through(*back + 2, a.union(&b)));
            }
            Step::Clear { held } => {
                // One side is empty: everything drawn came or went.
                std::mem::swap(&mut self.objects, held);
                let all = self.objects.iter().chain(held.iter());
                for (_, s) in all {
                    changed(bounds(&s.object));
                }
            }
            Step::Spotlight(other) => {
                std::mem::swap(&mut self.spotlight, other);
                changed(self.source(None).into());
            }
            Step::Frame { other, open } => {
                std::mem::swap(&mut self.frame, other);
                *open = false;
                changed(self.source(None).into());
            }
            Step::Crop { other } => {
                std::mem::swap(&mut self.crop, other);
                changed(RectF::from(self.canvas));
            }
            Step::Group(steps) => {
                for s in steps.iter_mut().rev() {
                    self.toggle(s, changed);
                }
                steps.reverse();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::{Color, Shape, ShapeKind, Stroke};
    use snip_geometry::PointF;

    fn doc() -> Document {
        Document::new(Size { w: 100, h: 100 })
    }

    fn dot(x: f32, width: f32) -> Object {
        Object::Stroke(Stroke {
            points: vec![PointF { x, y: 1.0 }, PointF { x, y: 1.0 }].into(),
            color: Color {
                r: 255,
                g: 0,
                b: 0,
                a: 255,
            },
            width,
            highlighter: false,
        })
    }

    fn ids(d: &Document) -> Vec<ObjectId> {
        d.objects().map(|(id, _)| id).collect()
    }

    #[test]
    fn frame_groups_end_at_undo_save_disable_and_other_edits() {
        use crate::frame::Background;
        let mut d = doc();
        let look = |n| {
            Some(Frame {
                shape: Default::default(),
                background: Background::Match(n),
            })
        };
        assert!(d.set_frame(look(0)));
        let first = d.revision();
        assert!(d.set_frame(look(1)));
        assert_ne!(first, d.revision());
        assert_eq!(d.picture_change(), PictureChange::Paint);
        assert_eq!(d.copy_for_painting().frame(), look(1).as_ref());
        assert!(d.undo());
        assert_eq!(d.picture_change(), PictureChange::Original);
        assert!(!d.can_undo());
        assert!(d.redo());
        assert!(d.set_frame(look(2)));
        let saving = d.revision();
        d.finish_frame();
        assert!(d.set_frame(look(0)));
        d.mark_saved_revision(Some(saving));
        d.add(dot(10., 4.));
        assert!(d.set_frame(look(1)));
        assert!(d.set_frame(None));
        assert!(d.set_frame(look(2)));
        for expected in [None, look(1), look(0), look(0), look(2), look(1), None] {
            assert!(d.undo());
            assert_eq!(d.frame(), expected.as_ref());
            assert_eq!(d.is_modified(), d.revision() != saving);
        }
        assert!(!d.undo());
    }

    #[test]
    fn frame_refuses_oversized_sheet_in_both_edit_orders() {
        let mut d = Document::new(Size { w: 65536, h: 12 });
        let frame = Frame {
            shape: Default::default(),
            background: crate::frame::Background::None,
        };
        assert!(!d.set_frame(Some(frame.clone())));
        assert!(!d.can_undo());
        assert!(d.set_crop(Some(Rect {
            left: 5,
            top: 0,
            right: 12,
            bottom: 10
        })));
        assert!(d.set_frame(Some(frame)));
        let rev = d.revision();
        assert!(!d.set_crop(None));
        assert_eq!(d.revision(), rev);
        assert_eq!(d.frame_layout().unwrap().size(), Size { w: 111, h: 114 });
    }

    #[test]
    fn a_painting_copy_keeps_the_layers_and_crop_without_the_undo_stacks() {
        let mut d = doc();
        let back = d.add(dot(4.0, 3.0));
        d.add(dot(8.0, 5.0));
        assert!(d.reorder(back, true));
        d.set_crop(Some(Rect {
            left: 2,
            top: 0,
            right: 12,
            bottom: 10,
        }));
        d.add(dot(20.0, 6.0));
        assert!(d.undo());

        let copy = d.copy_for_painting();
        assert_eq!(copy.canvas(), d.canvas());
        assert_eq!(copy.crop(), d.crop());
        assert_eq!(copy.get(back), d.get(back));
        assert!(copy.stamped().eq(d.stamped()));
        assert!(!copy.can_undo() && !copy.can_redo());
        assert!(d.can_undo() && d.redo());
        assert_eq!(copy.objects().count(), 2);
        assert_eq!(d.objects().count(), 3);
    }

    #[test]
    fn clear_is_one_step() {
        let mut d = doc();
        let added: Vec<_> = (0..3).map(|i| d.add(dot(i as f32, 4.0))).collect();
        assert!(d.clear());
        assert!(ids(&d).is_empty());
        assert!(!d.clear());
        assert!(d.undo());
        assert_eq!(ids(&d), added);
    }

    #[test]
    fn add_many_and_remove_many_are_one_step_each() {
        let mut d = doc();
        let first = d.add(dot(0.0, 4.0));
        let added = d.add_many((1..4).map(|i| dot(i as f32, 4.0)));
        assert_eq!(added.len(), 3);
        let all: Vec<_> = std::iter::once(first).chain(added.clone()).collect();
        assert_eq!(ids(&d), all);
        assert!(d.undo());
        assert_eq!(ids(&d), vec![first]);
        assert!(d.redo());
        assert_eq!(ids(&d), all);
        // Out of order, with one that is not there: the rest go, as one step.
        assert_eq!(d.remove_many(&[added[2], ObjectId(999), first]), 2);
        assert_eq!(ids(&d), vec![added[0], added[1]]);
        assert!(d.undo());
        assert_eq!(ids(&d), all, "back in their places");
        assert!(d.redo());
        assert_eq!(ids(&d), vec![added[0], added[1]]);
        // Nothing to add or remove: no step.
        assert!(d.add_many(std::iter::empty()).is_empty());
        assert_eq!(d.remove_many(&[ObjectId(999)]), 0);
        assert!(d.undo());
        assert_eq!(ids(&d), all);
    }

    #[test]
    fn grouped_add_works_with_and_without_a_known_length() {
        let mut exact = doc();
        let mut filtered = doc();
        let mut partial = doc();
        let marks = (0..13).map(|i| dot(i as f32, 3.0));
        let added = exact.add_many(marks.clone());
        let unknown = filtered.add_many(marks.clone().filter(|_| true));
        let prefix = marks.clone().take(3);
        let some = partial.add_many(prefix.chain(marks.skip(3).filter(|_| true)));
        assert_eq!(some, added);
        assert_eq!(unknown, added);
        assert_eq!(some.capacity(), unknown.capacity());
        assert!(exact.objects().eq(filtered.objects()));
        assert!(exact.objects().eq(partial.objects()));
        for drawing in [&mut exact, &mut filtered, &mut partial] {
            assert!(drawing.undo());
            assert!(drawing.objects().next().is_none());
            assert!(drawing.redo());
            assert_eq!(ids(drawing), added);
        }
    }

    #[test]
    fn new_change_discards_redo() {
        let mut d = doc();
        let first = d.add(dot(1.0, 4.0));
        assert!(d.undo());
        assert!(d.can_redo());
        // Even adding an identical dot starts a new branch with a fresh id.
        let second = d.add(dot(1.0, 4.0));
        assert_ne!(first, second);
        assert!(!d.can_redo());
    }

    #[test]
    fn replace_can_be_undone() {
        let mut d = doc();
        let id = d.add(dot(1.0, 4.0));
        assert!(d.replace(id, dot(1.0, 9.0)));
        assert_eq!(d.get(id), Some(&dot(1.0, 9.0)));
        assert!(d.undo());
        assert_eq!(d.get(id), Some(&dot(1.0, 4.0)));
        assert!(!d.replace(ObjectId(999), dot(1.0, 1.0)));
    }

    #[test]
    fn replace_again_amends_the_last_replace() {
        let mut d = doc();
        let id = d.add(dot(1.0, 4.0));
        assert!(d.replace_again(id, dot(1.0, 5.0)));
        let saving = d.revision();
        assert!(d.replace_again(id, dot(1.0, 6.0)));
        d.mark_saved_revision(Some(saving));
        assert!(
            d.is_modified(),
            "a late answer for the first slider position"
        );
        assert_eq!(d.get(id), Some(&dot(1.0, 6.0)));
        // One step for both: the first was a replace, the second amended it.
        assert!(d.undo());
        assert_eq!(d.get(id), Some(&dot(1.0, 4.0)));
        assert!(d.undo());
        assert!(ids(&d).is_empty());
        // Another object's replace in between: a step of its own.
        let a = d.add(dot(1.0, 4.0));
        let b = d.add(dot(2.0, 4.0));
        assert!(d.replace(a, dot(1.0, 5.0)));
        assert!(d.replace_again(b, dot(2.0, 5.0)));
        assert!(d.undo());
        assert_eq!(d.get(a), Some(&dot(1.0, 5.0)));
        assert!(!d.replace_again(ObjectId(999), dot(1.0, 1.0)));
    }

    #[test]
    fn reorder_preserves_ids_and_stamps_through_grouped_edits_and_undo() {
        let mut d = doc();
        let a = d.add(dot(1., 1.));
        let b = d.add(dot(2., 1.));
        let c = d.add(dot(3., 1.));
        let layers = |d: &Document| {
            d.stamped()
                .map(|(id, stamp, _)| (id, stamp))
                .collect::<Vec<_>>()
        };
        let original = layers(&d);
        d.mark_saved();
        assert!(!d.can_reorder(a, false));
        assert!(!d.reorder(c, true));
        assert!(!d.reorder(ObjectId(999), false));
        assert!(!d.is_modified());

        assert!(d.can_reorder(b, true));
        assert!(d.reorder(b, true));
        assert_eq!(layers(&d), [original[0], original[2], original[1]]);
        assert!(d.reorder(c, false));
        assert_eq!(layers(&d), [original[2], original[0], original[1]]);
        assert!(d.replace(c, dot(4., 1.)));
        assert_eq!(d.get(c), Some(&dot(4., 1.)));
        assert_eq!(d.remove_many(&[a, c]), 2);
        assert_eq!(layers(&d), [original[1]]);
        for _ in 0..4 {
            assert!(d.undo());
        }
        assert_eq!(layers(&d), original);
        assert!(d.ordered_by_id);
        assert!(!d.is_modified());
        assert!(!d.reorder(a, false));
        for _ in 0..4 {
            assert!(d.redo());
        }
        assert_eq!(layers(&d), [original[1]]);
    }

    #[test]
    fn remove_keeps_the_order_on_undo() {
        let mut d = doc();
        let a = d.add(dot(1.0, 4.0));
        let b = d.add(dot(2.0, 4.0));
        let c = d.add(dot(3.0, 4.0));
        assert!(d.remove(b));
        assert_eq!(ids(&d), vec![a, c]);
        assert!(d.undo());
        assert_eq!(ids(&d), vec![a, b, c]);
        assert!(!d.remove(ObjectId(999)));
    }

    #[test]
    fn picture_change_follows_the_current_edits_even_after_a_save() {
        let mut d = doc();
        let check = |drawing: &Document, expected| {
            assert_eq!(drawing.picture_change(), expected);
            assert_eq!(drawing.copy_for_painting().picture_change(), expected);
        };
        check(&d, PictureChange::Original);
        // Even an explicit full-size crop stays distinct from the original capture.
        assert!(d.set_crop(Some(Rect {
            left: 0,
            top: 0,
            right: 100,
            bottom: 100
        })));
        d.mark_saved();
        check(&d, PictureChange::Crop);
        d.add(dot(4., 3.));
        d.mark_saved();
        check(&d, PictureChange::Paint);
        assert!(d.clear());
        check(&d, PictureChange::Crop);
        assert!(d.undo());
        check(&d, PictureChange::Paint);
        assert!(d.undo());
        check(&d, PictureChange::Crop);
        assert!(d.set_crop(None));
        assert!(!d.can_redo());
        check(&d, PictureChange::Original);
        let id = d.add(dot(2., 2.));
        check(&d, PictureChange::Paint);
        assert!(d.remove(id));
        check(&d, PictureChange::Original);
    }

    #[test]
    fn crop_is_undoable_and_marks_modified() {
        let mut d = doc();
        let r = Rect {
            left: 1,
            top: 2,
            right: 30,
            bottom: 40,
        };
        assert!(!d.is_modified());
        assert!(d.set_crop(Some(r)));
        assert_eq!(d.crop(), Some(r));
        assert!(d.is_modified());
        assert!(!d.set_crop(Some(r)));
        assert!(d.undo());
        assert_eq!(d.crop(), None);
    }

    #[test]
    fn mark_saved_tracks_position_in_history() {
        let mut d = doc();
        d.add(dot(1.0, 4.0));
        d.mark_saved();
        assert!(!d.is_modified());
        d.undo();
        assert!(d.is_modified());
        d.redo();
        assert!(!d.is_modified());
    }

    #[test]
    fn saved_state_lost_to_a_new_branch_stays_modified() {
        let mut d = doc();
        d.add(dot(1.0, 4.0));
        d.mark_saved();
        d.undo();
        d.add(Object::Shape(Shape {
            kind: ShapeKind::Oval,
            ..Shape::default()
        }));
        assert!(d.is_modified());
        d.undo();
        assert!(d.is_modified());
    }
}
