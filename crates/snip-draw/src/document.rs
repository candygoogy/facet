//! A drawing: the objects back to front, an optional crop, and the undo history.

use snip_geometry::{Rect, RectF, Size};

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::history::{History, Step};
use crate::object::{Object, ObjectId};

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
    }
    Stamped {
        object: o,
        stamp: NEXT_STAMP.fetch_add(1, Ordering::Relaxed),
        point_bounds: OnceLock::new(),
    }
}

/// A drawing over a picture of `canvas` pixels.
#[derive(Debug, Clone)]
pub struct Document {
    canvas: Size,
    /// Back to front.
    objects: Vec<(ObjectId, Stamped)>,
    crop: Option<Rect>,
    next_id: u64,
    history: History,
}

impl Document {
    /// An empty drawing over a picture of `canvas` pixels.
    pub fn new(canvas: Size) -> Document {
        Document {
            canvas,
            objects: Vec::new(),
            crop: None,
            next_id: 1,
            history: History::new(),
        }
    }

    /// The picture's size.
    pub fn canvas(&self) -> Size {
        self.canvas
    }

    /// The objects, back to front.
    pub fn objects(&self) -> impl DoubleEndedIterator<Item = (ObjectId, &Object)> {
        self.objects.iter().map(|(id, s)| (*id, &s.object))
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
        let mut ids = Vec::new();
        let mut steps = Vec::new();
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
        // Not over a saved state either: the change must show as unsaved.
        let amends = self.history.undone.is_empty()
            && self.history.is_modified()
            && matches!(self.history.done.last(), Some(Step::Replace { index: i, .. }) if *i == index);
        if amends {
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

    /// Sets or removes the crop. One undo step if it changed.
    pub fn set_crop(&mut self, r: Option<Rect>) -> bool {
        if r == self.crop {
            return false;
        }
        let other = std::mem::replace(&mut self.crop, r);
        self.history.push(Step::Crop { other });
        true
    }

    /// Undoes the last step.
    pub fn undo(&mut self) -> bool {
        let Some(mut step) = self.history.done.pop() else {
            return false;
        };
        self.toggle(&mut step);
        self.history.undone.push(step);
        true
    }

    /// Redoes the last undone step.
    pub fn redo(&mut self) -> bool {
        let Some(mut step) = self.history.undone.pop() else {
            return false;
        };
        self.toggle(&mut step);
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
        self.history.mark_saved();
    }

    fn index_of(&self, id: ObjectId) -> Option<usize> {
        // Ids grow back to front, so the list is sorted by id.
        self.objects.binary_search_by_key(&id, |(i, _)| *i).ok()
    }

    /// Swaps what the step holds with what the document holds: undo and redo alike.
    fn toggle(&mut self, step: &mut Step) {
        match step {
            Step::Presence { index, id, held } => match held.take() {
                Some(object) => self.objects.insert(*index, (*id, object)),
                None => *held = Some(self.objects.remove(*index).1),
            },
            Step::Replace { index, other } => {
                std::mem::swap(&mut self.objects[*index].1, other);
            }
            Step::Clear { held } => std::mem::swap(&mut self.objects, held),
            Step::Crop { other } => std::mem::swap(&mut self.crop, other),
            Step::Group(steps) => {
                for s in steps.iter_mut().rev() {
                    self.toggle(s);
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
            points: vec![PointF { x, y: 1.0 }, PointF { x, y: 1.0 }],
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
    fn new_change_discards_redo() {
        let mut d = doc();
        d.add(dot(1.0, 4.0));
        assert!(d.undo());
        assert!(d.can_redo());
        d.add(dot(2.0, 4.0));
        assert!(!d.can_redo());
    }

    #[test]
    fn ids_are_never_reused() {
        let mut d = doc();
        let a = d.add(dot(1.0, 4.0));
        d.undo();
        let b = d.add(dot(1.0, 4.0));
        assert_ne!(a, b);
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
        assert!(d.replace_again(id, dot(1.0, 6.0)));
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
