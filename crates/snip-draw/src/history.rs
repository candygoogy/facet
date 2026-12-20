//! The undo history: each step stores the change itself, so it can be undone and redone
//! without copies of the whole document.
//!
//! Every step is a swap between the document and the step: it holds whatever the document
//! does not hold right now (the removed object, the replaced version, the old crop). Undoing
//! and redoing are the same move, [`Step`] applied by `Document::toggle`, and no object is
//! ever copied.

use snip_geometry::Rect;

use crate::document::Stamped;
use crate::object::ObjectId;

/// One undo step.
#[derive(Debug, Clone)]
pub(crate) enum Step {
    /// An object came in or went out at `index`: `held` is `Some` while it is out.
    Presence {
        index: usize,
        id: ObjectId,
        held: Option<Stamped>,
    },
    /// The object at `index` was swapped; `other` is the version not in the document.
    Replace { index: usize, other: Stamped },
    /// Adjacent layers changed places. Swap the ID lookup mode along with them.
    Reorder { back: usize, ordered: bool },
    /// "Erase all": `held` holds the objects while they are out (the document then has none).
    Clear { held: Vec<(ObjectId, Stamped)> },
    /// The crop changed; `other` is the one not in force.
    Crop { other: Option<Rect> },
    /// Several steps as one (Redact text's boxes, Remove all redactions): undone last
    /// first. `Document::toggle` reverses the list each time, so the next toggle runs it
    /// the other way.
    Group(Vec<Step>),
}

/// Undo and redo stacks, plus where in them the drawing was last saved.
#[derive(Debug, Clone)]
pub(crate) struct History {
    pub(crate) done: Vec<Step>,
    pub(crate) undone: Vec<Step>,
    /// The length of `done` when last saved; `None` once that state can't come back.
    saved_at: Option<usize>,
}

impl History {
    pub(crate) fn new() -> History {
        History {
            done: Vec::new(),
            undone: Vec::new(),
            saved_at: Some(0),
        }
    }

    /// Records a new step: the redo steps are gone, and a save among them can't come back.
    pub(crate) fn push(&mut self, step: Step) {
        self.undone.clear();
        if self.saved_at.is_some_and(|s| s > self.done.len()) {
            self.saved_at = None;
        }
        self.done.push(step);
        debug_assert!(self.undone.is_empty());
        debug_assert!(
            self.saved_at.is_none_or(|s| s <= self.done.len()),
            "saved_at cursor must not exceed done.len() after push"
        );
    }

    pub(crate) fn mark_saved(&mut self) {
        self.saved_at = Some(self.done.len());
        debug_assert!(self.saved_at == Some(self.done.len()));
    }

    pub(crate) fn is_modified(&self) -> bool {
        debug_assert!(
            self.saved_at
                .is_none_or(|s| s <= self.done.len() + self.undone.len()),
            "saved_at cursor exceeds total undo/redo history length"
        );
        self.saved_at != Some(self.done.len())
    }
}
