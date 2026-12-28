//! The pointer as Windows shows it, for the overlay's log and the freeze.

mod picture;
pub use picture::{CursorFormat, CursorImage};

use windows::Win32::Graphics::Gdi::{BITMAP, DeleteObject, GetObjectW, HMONITOR};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetSystemMetricsForDpi, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    CURSOR_SHOWING, CURSORINFO, GetCursorInfo, GetIconInfo, HICON, ICONINFO, SM_CXCURSOR,
    SM_CYCURSOR,
};
use windows::core::w;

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

/// The pointer size Windows uses when the setting cannot be read (Settings, Accessibility,
/// Mouse pointer: size 1), at 96 DPI.
const BASE_SIZE_DEFAULT: u32 = 32;

/// The largest side a pointer is drawn at can be no more than this; anything above it is
/// taken as a reading gone wrong.
const EXTENT_MAX: u32 = 1024;

/// The largest side, in physical pixels, at which the pointer shape `handle` may be drawn on
/// `monitor`: the largest of the shape's own bitmap, the pointer size setting
/// (`CursorBaseSize`) and the system's cursor size, both for the monitor's DPI. An
/// over-estimate on purpose, as it bounds where a pointer drawn into a picture can be.
/// `None` when the shape or the monitor's DPI cannot be read. A few system calls: not for
/// a latency-critical path.
pub fn pointer_extent(handle: isize, monitor: isize) -> Option<u32> {
    let (mut dpi, mut dpi_y) = (0u32, 0u32);
    // SAFETY: plain call; an invalid monitor handle makes it fail.
    unsafe {
        GetDpiForMonitor(
            HMONITOR(monitor as *mut _),
            MDT_EFFECTIVE_DPI,
            &mut dpi,
            &mut dpi_y,
        )
    }
    .ok()?;
    let bitmap = shape_side(handle)?;
    // SAFETY: plain calls.
    let metric = unsafe {
        GetSystemMetricsForDpi(SM_CXCURSOR, dpi).max(GetSystemMetricsForDpi(SM_CYCURSOR, dpi))
    };
    let extent = extent_from(
        bitmap,
        base_size(),
        dpi.max(dpi_y),
        u32::try_from(metric).unwrap_or(0),
    );
    (extent <= EXTENT_MAX).then_some(extent)
}

/// [`pointer_extent`]'s arithmetic: the largest of `bitmap`, `base` scaled from 96 DPI to
/// `dpi` (rounded up) and `metric`.
pub fn extent_from(bitmap: u32, base: u32, dpi: u32, metric: u32) -> u32 {
    let scaled = (u64::from(base) * u64::from(dpi)).div_ceil(96);
    bitmap
        .max(u32::try_from(scaled).unwrap_or(u32::MAX))
        .max(metric)
}

/// The pointer size setting, in pixels at 96 DPI.
fn base_size() -> u32 {
    let mut value = 0u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: `value` and `size` are live locals of the sizes passed.
    let read = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Control Panel\\Cursors"),
            w!("CursorBaseSize"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut value).cast()),
            Some(&mut size),
        )
    };
    if read.is_ok() && value > 0 {
        value
    } else {
        BASE_SIZE_DEFAULT
    }
}

/// The larger side of the pointer shape `handle`'s bitmap.
fn shape_side(handle: isize) -> Option<u32> {
    shape(handle).map(|s| s.w.max(s.h))
}

/// Where the hotspot of pointer shape `handle` sits in its bitmap, as fractions of the
/// bitmap's width and height (0 to 1): at any size the shape is drawn, that share of it lies
/// left of and above the hotspot. `None` when the shape cannot be read.
pub fn pointer_hotspot(handle: isize) -> Option<(f32, f32)> {
    let s = shape(handle)?;
    hotspot_share(s.hot_x, s.hot_y, s.w, s.h)
}

/// [`pointer_hotspot`]'s arithmetic: the hotspot `x`, `y` of a `w` x `h` bitmap as shares
/// of it, clamped to the bitmap; `None` for an empty one.
pub fn hotspot_share(x: u32, y: u32, w: u32, h: u32) -> Option<(f32, f32)> {
    (w > 0 && h > 0).then(|| ((x.min(w) as f32 / w as f32), (y.min(h) as f32 / h as f32)))
}

/// A pointer shape's bitmap size and hotspot, in the bitmap's pixels.
struct Shape {
    w: u32,
    h: u32,
    hot_x: u32,
    hot_y: u32,
}

/// The size and hotspot of the pointer shape `handle`'s bitmap (a monochrome shape's mask
/// holds its AND and XOR halves one above the other).
fn shape(handle: isize) -> Option<Shape> {
    let mut info = ICONINFO::default();
    // SAFETY: `info` is a live local; an invalid handle makes the call fail.
    unsafe { GetIconInfo(HICON(handle as *mut _), &mut info) }.ok()?;
    let side = |bitmap: windows::Win32::Graphics::Gdi::HBITMAP| -> Option<(u32, u32)> {
        if bitmap.is_invalid() {
            return None;
        }
        let mut bm = BITMAP::default();
        // SAFETY: `bm` is a live BITMAP of the size passed.
        let n = unsafe {
            GetObjectW(
                bitmap.into(),
                size_of::<BITMAP>() as i32,
                Some((&raw mut bm).cast()),
            )
        };
        (n != 0).then(|| (bm.bmWidth.unsigned_abs(), bm.bmHeight.unsigned_abs()))
    };
    let colour = side(info.hbmColor);
    let mask = side(info.hbmMask);
    // SAFETY: GetIconInfo made both bitmaps for the caller, who deletes them.
    unsafe {
        if !info.hbmColor.is_invalid() {
            let _ = DeleteObject(info.hbmColor.into());
        }
        if !info.hbmMask.is_invalid() {
            let _ = DeleteObject(info.hbmMask.into());
        }
    }
    let (w, h) = match (colour, mask) {
        (Some(size), _) => size,
        (None, Some((w, h))) => (w, h / 2),
        (None, None) => return None,
    };
    Some(Shape {
        w,
        h,
        hot_x: info.xHotspot,
        hot_y: info.yHotspot,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_extent_is_the_largest_of_the_shape_the_setting_and_the_metric() {
        // 100 %: a 32 px shape, size 1.
        assert_eq!(extent_from(32, 32, 96, 32), 32);
        // 150 %: the setting scales to 48 though the shape is 32.
        assert_eq!(extent_from(32, 32, 144, 48), 48);
        // 125 %: 32 * 1.25 = 40.
        assert_eq!(extent_from(32, 32, 120, 32), 40);
        // A large pointer size (setting 128) at 175 %: 224, rounded up.
        assert_eq!(extent_from(64, 128, 168, 48), 224);
        // A shape larger than everything else wins.
        assert_eq!(extent_from(256, 32, 96, 32), 256);
    }
}
