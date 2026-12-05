//! The pointer as Windows shows it, for the overlay's log and the freeze.

use windows::Win32::UI::WindowsAndMessaging::{CURSOR_SHOWING, CURSORINFO, GetCursorInfo};

/// The pointer as Windows shows it, from `GetCursorInfo`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorState {
    /// 0: hidden; 1 (`CURSOR_SHOWING`): showing; 2 (`CURSOR_SUPPRESSED`): not drawn because
    /// touch or pen is in use.
    pub flags: u32,
    /// The shape shown (0: none, the pointer cannot be seen), to compare with a handle from
    /// `LoadCursorW`.
    pub handle: isize,
    /// Where the pointer is across, in desktop pixels.
    pub x: i32,
    /// Where the pointer is down, in desktop pixels.
    pub y: i32,
}

impl CursorState {
    /// Whether a pointer is drawn: showing, with a shape.
    pub fn drawn(&self) -> bool {
        self.flags & CURSOR_SHOWING.0 != 0 && self.handle != 0
    }
}

/// The pointer's state, or `None` when Windows cannot tell.
pub fn cursor_state() -> Option<CursorState> {
    let mut info = CURSORINFO {
        cbSize: size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `info` is a live local with `cbSize` set, as GetCursorInfo requires.
    unsafe { GetCursorInfo(&mut info) }.ok()?;
    Some(CursorState {
        flags: info.flags.0,
        handle: info.hCursor.0 as isize,
        x: info.ptScreenPos.x,
        y: info.ptScreenPos.y,
    })
}
