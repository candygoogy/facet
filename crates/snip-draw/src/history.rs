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
    Spotlight(Option<std::sync::Arc<crate::spotlight::Spotlight>>),
    /// An object came in or went out at `index`: `held` is `Some` while it is out.
    Presence {
        index: usize,
        id: ObjectId,
        held: Option<Stamped>,
    },
    /// The object at `index` was swapped; `other` is the version not in the document.
    Replace {
        index: usize,
        other: Stamped,
    },
    /// Adjacent layers changed places. Swap the ID lookup mode along with them.
    Reorder {
        back: usize,
        ordered: bool,
    },
    /// "Erase all": `held` holds the objects while they are out (the document then has none).
    Clear {
        held: Vec<(ObjectId, Stamped)>,
    },
    /// The crop changed; `other` is the one not in force.
    Crop {
        other: Option<Rect>,
    },
    /// Only consecutive adjustments can amend an open frame step.
    Frame {
        other: Option<std::sync::Arc<crate::frame::Frame>>,
        open: bool,
    },
    /// Several steps as one (Redact text's boxes, Remove all redactions): undone last
    /// first. `Document::toggle` reverses the list each time, so the next toggle runs it
    /// the other way.
    Group(Vec<Step>),
}

/// A step carries the revision it produced, even while undone. A new branch or
/// another slider position at the same depth gets a new number.
fn next_revision() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Undo and redo stacks, plus the revision most recently written.
#[derive(Debug, Clone)]
pub(crate) struct History {
    pub(crate) done: Vec<(Step, u64)>,
    pub(crate) undone: Vec<(Step, u64)>,
    saved: u64,
}

impl History {
    pub(crate) fn new() -> History {
        History {
            done: Vec::new(),
            undone: Vec::new(),
            saved: 0,
        }
    }

    /// Records a new step. No later save answer can revive a discarded revision.
    pub(crate) fn push(&mut self, step: Step) {
        self.undone.clear();
        self.done.push((step, next_revision()));
        debug_assert!(self.undone.is_empty());
        debug_assert!(self.is_modified());
    }

    /// A slider may amend the last replace, except across a saved point.
    pub(crate) fn amend_replace(&mut self, index: usize) -> bool {
        if self.undone.is_empty()
            && self.is_modified()
            && let Some((Step::Replace { index: i, .. }, revision)) = self.done.last_mut()
            && *i == index
        {
            *revision = next_revision();
            return true;
        }
        false
    }

    pub(crate) fn revision(&self) -> u64 {
        self.done.last().map_or(0, |(_, revision)| *revision)
    }

    pub(crate) fn amend_spotlight(&mut self) -> bool {
        if self.undone.is_empty()
            && self.is_modified()
            && let Some((Step::Spotlight(_), revision)) = self.done.last_mut()
        {
            *revision = next_revision();
            return true;
        }
        false
    }

    pub(crate) fn amend_frame(&mut self) -> bool {
        if self.undone.is_empty()
            && self.is_modified()
            && let Some((Step::Frame { open: true, .. }, revision)) = self.done.last_mut()
        {
            *revision = next_revision();
            return true;
        }
        false
    }

    pub(crate) fn finish_frame(&mut self) {
        if let Some((Step::Frame { open, .. }, _)) = self.done.last_mut() {
            *open = false;
        }
    }

    pub(crate) fn mark_saved(&mut self, revision: Option<u64>) {
        // For an unknown save, reserve a revision that no step can ever have.
        // One word leaves room for the optional frame without growing Document.
        self.saved = revision.unwrap_or_else(next_revision);
    }

    pub(crate) fn is_modified(&self) -> bool {
        self.saved != self.revision()
    }
}
