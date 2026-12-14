//! Read-only questions the end-to-end harness asks a test overlay. Only integers
//! cross the process boundary. Zero means no answer yet, including a busy window.

use snip_geometry::Rect;

/// WM_APP + 0x52. The question is in wParam.
pub const MESSAGE: u32 = 0x8000 + 0x52;
/// Entrance over, nothing lit, the pattern window in lParam has a child in the tree.
pub const READY: usize = 1;
/// The lit zone of the last submitted frame.
pub const LIT: usize = 2;
/// No zone in the selection or the last submitted frame.
pub const DARK: usize = 3;
/// The rectangle being placed with the keyboard.
pub const KEYBOARD: usize = 4;
/// Ctrl+C reached the overlay with no target.
pub const COPY_IGNORED: usize = 5;
/// The breadcrumb is on a hint layer.
pub const CRUMB: usize = 6;
/// Its timeout and the layer's fade are both over.
pub const FADED: usize = 7;
/// The session and its exit ended and all hint layers were cleared.
pub const HIDDEN: usize = 8;
/// Cumulative marks paints across all monitors. Compare within a capture.
pub const MARKS: usize = 9;

/// The pattern's rectangles are on the primary monitor, with nonnegative
/// coordinates. The four edges fit in one x64 window message result.
pub fn rectangle(r: Rect) -> usize {
    let [Ok(l), Ok(t), Ok(r), Ok(b)] = [r.left, r.top, r.right, r.bottom].map(u16::try_from) else {
        return 0;
    };
    ((u64::from(l) << 48) | (u64::from(t) << 32) | (u64::from(r) << 16) | u64::from(b)) as usize
}
