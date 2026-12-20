//! System queries checked against what Windows reports directly.

use snip_geometry::Rect;
use snip_win::{monitors, set_dpi_awareness};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

#[test]
fn monitors_cover_the_virtual_screen() {
    set_dpi_awareness().unwrap();
    let layout = monitors().unwrap();
    // SAFETY: GetSystemMetrics takes a constant index and has no other requirements.
    let (x, y, w, h) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    assert_eq!(
        layout.virtual_bounds(),
        Rect {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h
        }
    );
}
