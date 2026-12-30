//! Snapshot exactly the edit Save would use. A failed flatten has no fallback.

use std::path::Path;
use std::sync::Arc;

use snip_win::share::{self, Job};

use super::Editor;

impl Editor {
    /// Start from an editor request after UI dispatch has released State.
    /// Keep the revision with the job to discard stale completions.
    pub fn share_picture(&self, data: &Path) -> Result<(u64, Job), &'static str> {
        let mut state = self.state.try_borrow_mut().map_err(|_| share::FAILED)?;
        if state.closed || state.closing || state.crop.is_some() {
            return Err(share::FAILED);
        }
        crate::sharing::can_share(state.saves_out != 0, state.failed_save)?;
        state.finish_drag();
        state.end_press();
        let drawing = state.markup.doc.revision();
        let original = super::uses_original_pixels(&state.markup.doc);
        let pixels = state.save_input(drawing, original).ok_or(share::FAILED)?;
        let answers = Arc::clone(&state.answers);
        let owner = state.hwnd.0 as isize;
        let wake = Arc::new(move || answers.wake(owner));
        let job = crate::sharing::picture(data, pixels, wake)?;
        Ok((drawing, job))
    }

    /// Check again at the UI wake, before giving the snapshot to Windows.
    pub fn share_is_current(&self, drawing: u64) -> bool {
        self.state.try_borrow().is_ok_and(|state| {
            !state.closed
                && !state.closing
                && state.saves_out == 0
                && !state.failed_save
                && state.crop.is_none()
                && state.markup.doc.revision() == drawing
        })
    }
}
