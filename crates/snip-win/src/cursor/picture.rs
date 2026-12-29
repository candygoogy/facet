//! A private copy of the pointer at the freeze. Its owner can replace or destroy the
//! original as soon as the capture overlay opens.

use super::{CursorState, EXTENT_MAX, shape};
use snip_geometry::Rect;
use windows::Win32::Foundation::{
    ERROR_INVALID_CURSOR_HANDLE, ERROR_INVALID_ICON_HANDLE, ERROR_INVALID_PARAMETER, ERROR_SUCCESS,
    HANDLE, SetLastError,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, HBITMAP, HDC, HGDIOBJ, SelectObject,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CURSOR_SUPPRESSED, CopyImage, CreateIconIndirect, DI_NORMAL, DestroyCursor, DrawIconEx,
    HCURSOR, HICON, ICONINFO, IMAGE_CURSOR, LR_DEFAULTCOLOR,
};

/// An owned pointer and the rectangle it covers, in desktop pixels. Does not move with
/// the live pointer. Release it once the frozen pictures have been drawn.
pub struct CursorImage {
    cursor: OwnedCursor,
    bounds: Rect,
}

struct OwnedCursor(HCURSOR);

/// How Desktop Duplication supplies a separate pointer's current frame.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CursorFormat {
    /// Two 1-bit planes, AND above XOR.
    Monochrome,
    /// BGRA, with alpha.
    Colour,
    /// BGRA, where the high byte is a mask (0 for copy, 255 for XOR).
    Masked,
}

struct Plane(HBITMAP);

impl Drop for Plane {
    fn drop(&mut self) {
        // SAFETY: this bitmap is private to the cursor constructor and never selected.
        let _ = unsafe { DeleteObject(self.0.into()) };
    }
}

impl Plane {
    fn new(w: u32, h: u32, depth: u32, bits: &[u8]) -> Option<Self> {
        let pitch = (w * depth).div_ceil(16) * 2;
        if bits.len() != (pitch * h) as usize {
            return None;
        }
        // SAFETY: sizes are limited to two EXTENT_MAX-square planes, 1 or 32 bpp,
        // and bits holds the full number of word-aligned rows.
        let b = unsafe { CreateBitmap(w as i32, h as i32, 1, depth, Some(bits.as_ptr().cast())) };
        (!b.is_invalid()).then_some(Self(b))
    }
}

impl Drop for OwnedCursor {
    fn drop(&mut self) {
        // SAFETY: CopyImage made a private copy without LR_COPYRETURNORG.
        let _ = unsafe { DestroyCursor(self.0) };
    }
}

impl CursorState {
    /// Physical bounds of the current pointer bitmap, including the part on a
    /// neighbouring monitor. Does not copy or draw the cursor.
    pub fn image_bounds(self) -> Option<Rect> {
        if !self.drawn() || self.flags & CURSOR_SUPPRESSED.0 != 0 {
            return None;
        }
        let s = shape(self.handle)?;
        if s.w == 0 || s.h == 0 || s.w.max(s.h) > EXTENT_MAX || s.hot_x >= s.w || s.hot_y >= s.h {
            return None;
        }
        // GetIconInfo reports physical bitmap pixels, including the hotspot. Scaling
        // either again for the monitor would move the tip on a mixed-DPI desktop.
        let left = self.x.checked_sub(s.hot_x as i32)?;
        let top = self.y.checked_sub(s.hot_y as i32)?;
        Some(Rect {
            left,
            top,
            right: left.checked_add(s.w as i32)?,
            bottom: top.checked_add(s.h as i32)?,
        })
    }

    /// Copies the shape while it is still current. A hidden or suppressed pointer,
    /// or one whose owner already destroyed it, contributes nothing.
    pub fn copy_image(self) -> Option<CursorImage> {
        if !self.drawn() || self.flags & CURSOR_SUPPRESSED.0 != 0 {
            return None;
        }
        // SAFETY: the handle is only passed to USER32. A stale cursor makes the call
        // fail. Zero dimensions keep its own bitmap size, including a large pointer.
        let copy = unsafe {
            CopyImage(
                HANDLE(self.handle as *mut _),
                IMAGE_CURSOR,
                0,
                0,
                LR_DEFAULTCOLOR,
            )
        }
        .ok()?;
        let cursor = OwnedCursor(HCURSOR(copy.0));
        let bounds = Self {
            handle: copy.0 as isize,
            ..self
        }
        .image_bounds()?;
        Some(CursorImage { cursor, bounds })
    }

    /// Also tell the caller whether to look for an animation frame in Desktop
    /// Duplication. CopyImage can flatten an animation. Compare the original's
    /// frames on the same background, keeping the copy even if drawing fails.
    pub fn copy_for_capture(self) -> Option<(CursorImage, bool)> {
        let image = self.copy_image()?;
        let r = image.bounds;
        let cursor = HCURSOR(self.handle as *mut _);
        let animated = Canvas::new(r).is_some_and(|mut dib| {
            let mut first = vec![0x71; r.width() as usize * r.height() as usize * 4];
            if !dib.draw_step(cursor, r, &mut first, 0) {
                return false;
            }
            let mut next = vec![0; first.len()];
            animation_changes(|step| {
                next.fill(0x71);
                dib.draw_step(cursor, r, &mut next, step)
                    .then(|| first != next)
            })
        });
        Some((image, animated))
    }
}

/// Only a different, successfully drawn frame proves animation. A cursor can
/// pause for several steps at first, so always compare through step three.
fn animation_changes(mut different: impl FnMut(u32) -> Option<bool>) -> bool {
    if (1..=3).any(|step| different(step) == Some(true)) {
        return true;
    }

    // DrawIconEx ignores the step for a static cursor. If a late step is
    // rejected, look for a shorter animation. Check the first eight steps,
    // then bisect for a different last frame. This bounds the work even on
    // a broken handle. A change only at an unsampled step can still be missed.
    let mut end = 255;
    if let Some(changed) = different(end) {
        return changed;
    }
    let mut next = 4;
    while next < end {
        let step = if next < 8 {
            next
        } else {
            next + (end - next) / 2
        };
        match different(step) {
            Some(true) => return true,
            Some(false) => next = step + 1,
            None => end = step,
        }
    }
    false
}

impl CursorImage {
    /// Keeps the frame Windows was displaying, including the current step of an
    /// animation. `bounds` starts at the top-left reported with the frame. It has
    /// the drawn height, half the buffer height for a monochrome shape.
    pub fn from_frame(
        bounds: Rect,
        format: CursorFormat,
        pitch: u32,
        bytes: &[u8],
    ) -> Option<Self> {
        let (w, h) = (bounds.width(), bounds.height());
        if bounds.is_empty() || w.max(h) > EXTENT_MAX {
            return None;
        }
        let mono = format == CursorFormat::Monochrome;
        let row = if mono { w.div_ceil(8) } else { w * 4 };
        let lines = if mono { 2 * h } else { h };
        if pitch < row || bytes.len() < pitch.checked_mul(lines)? as usize {
            return None;
        }
        let stride = w.div_ceil(16) as usize * 2;
        let mut mask = vec![0u8; stride * lines as usize];
        let mut colour = Vec::new();
        let rows = bytes.chunks_exact(pitch as usize).take(lines as usize);
        for (src, and) in rows.zip(mask.chunks_exact_mut(stride)) {
            let src = &src[..row as usize];
            match format {
                CursorFormat::Monochrome => and[..src.len()].copy_from_slice(src),
                CursorFormat::Colour => colour.extend_from_slice(src),
                CursorFormat::Masked => {
                    for (x, pixel) in src.as_chunks::<4>().0.iter().enumerate() {
                        match pixel[3] {
                            0 => {}
                            255 => and[x / 8] |= 128 >> (x % 8),
                            _ => return None,
                        }
                        colour.extend_from_slice(&[pixel[0], pixel[1], pixel[2], 0]);
                    }
                }
            }
        }
        // An entirely transparent colour frame would otherwise be interpreted by
        // USER32 as a legacy cursor with no alpha channel.
        if format == CursorFormat::Colour && colour.as_chunks::<4>().0.iter().all(|p| p[3] == 0) {
            mask.fill(255);
            colour.fill(0);
        }
        let mask = Plane::new(w, lines, 1, &mask)?;
        let colour = if mono {
            None
        } else {
            Some(Plane::new(w, h, 32, &colour)?)
        };
        let info = ICONINFO {
            hbmMask: mask.0,
            hbmColor: colour.as_ref().map_or_else(HBITMAP::default, |c| c.0),
            ..Default::default()
        };
        // SAFETY: both bitmaps are live and not selected. USER32 copies them into
        // an independent cursor. DrawIconEx positions it by its top-left.
        let icon = unsafe { CreateIconIndirect(&info) }.ok()?;
        Some(Self {
            cursor: OwnedCursor(HCURSOR(icon.0)),
            bounds,
        })
    }

    /// The full pointer rectangle, before clipping against monitors or a selection.
    pub fn bounds(&self) -> Rect {
        self.bounds
    }

    /// Draws only the intersection with one monitor. The packed BGRA rows of that
    /// part supply the real background: a monochrome text cursor can invert it and
    /// a colour cursor can blend with it. Returns false without altering the pixels
    /// when the part is invalid or Windows cannot draw the pointer.
    pub fn draw(&self, part: Rect, pixels: &mut [u8]) -> bool {
        self.bounds.intersect(&part) == Some(part)
            && Canvas::new(part)
                .is_some_and(|mut dib| dib.draw_step(self.cursor.0, self.bounds, pixels, 0))
    }
}

/// A draw on a private memory DC can fail during the exit of another
/// process, leaving the calling thread's last error untouched. Try again on
/// the same handles. Only trust an error code after clearing the old one.
fn draw_flushed(mut draw: impl FnMut() -> windows::core::Result<()>) -> windows::core::Result<()> {
    let mut retries = 0;
    loop {
        if retries != 0 {
            // SAFETY: only changes the last error on this thread.
            unsafe { SetLastError(ERROR_SUCCESS) };
        }
        let drawn = draw();
        // SAFETY: finish this thread's GDI work before reading or restoring the DIB.
        unsafe { GdiFlush() }.ok()?;
        let Err(error) = drawn else {
            return Ok(());
        };
        if retries != 0 {
            // A stale handle or a step beyond an animation is a normal failure.
            if retries == 2
                || error.code() == ERROR_INVALID_PARAMETER.to_hresult()
                || error.code() == ERROR_INVALID_CURSOR_HANDLE.to_hresult()
                || error.code() == ERROR_INVALID_ICON_HANDLE.to_hresult()
            {
                return Err(error);
            }
            // A burst of failures can outlast several immediate attempts.
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        retries += 1;
    }
}

impl Canvas {
    fn draw_step(&mut self, cursor: HCURSOR, bounds: Rect, pixels: &mut [u8], step: u32) -> bool {
        let part = self.part;
        // SAFETY: the live memory DC clips the full shape at its edges. USER32
        // validates the cursor handle, which its owner may already have released.
        self.draw_into(pixels, |dc| unsafe {
            DrawIconEx(
                dc,
                bounds.left - part.left,
                bounds.top - part.top,
                HICON(cursor.0),
                bounds.width() as i32,
                bounds.height() as i32,
                step,
                None,
                DI_NORMAL,
            )
        })
    }

    fn draw_into(
        &mut self,
        pixels: &mut [u8],
        mut draw: impl FnMut(HDC) -> windows::core::Result<()>,
    ) -> bool {
        if pixels.len() != self.part.width() as usize * self.part.height() as usize * 4 {
            return false;
        }
        let drawn = draw_flushed(|| {
            // Start every attempt from the original background. An inverting
            // cursor painted twice would disappear.
            // SAFETY: the private 32-bit top-down DIB has exactly pixels.len() bytes.
            // Any previous step was flushed. No slice into it spans a GDI call.
            unsafe { std::ptr::copy_nonoverlapping(pixels.as_ptr(), self.bits, pixels.len()) };
            draw(self.dc)
        });
        if drawn.is_err() {
            return false;
        }
        // SAFETY: the flushed DIB is still live and the same size as the slice.
        unsafe { std::ptr::copy_nonoverlapping(self.bits, pixels.as_mut_ptr(), pixels.len()) };
        // The unused high byte can be zero after a mask operation.
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel[3] = 255;
        }
        true
    }
}

/// A cursor-sized memory DC. Its bitmap is never selected into any other DC.
struct Canvas {
    part: Rect,
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
}

impl Canvas {
    fn new(part: Rect) -> Option<Self> {
        let header = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: part.width() as i32,
                biHeight: -(part.height() as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        // SAFETY: dimensions are bounded by EXTENT_MAX. Both pointers are valid and
        // Windows allocates the bits with the bitmap.
        let bitmap =
            unsafe { CreateDIBSection(None, &header, DIB_RGB_COLORS, &mut bits, None, 0) }.ok()?;
        // SAFETY: a new memory DC owned by this thread.
        let dc = unsafe { CreateCompatibleDC(None) };
        let mut canvas = Self {
            part,
            dc,
            bitmap,
            old: HGDIOBJ::default(),
            bits: bits.cast(),
        };
        if dc.is_invalid() || bits.is_null() {
            return None;
        }
        // SAFETY: both handles are live, and this bitmap is not selected elsewhere.
        canvas.old = unsafe { SelectObject(dc, bitmap.into()) };
        (!canvas.old.is_invalid()).then_some(canvas)
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: restore the DC's own bitmap if selection succeeded, then release
        // only the two objects we created. This also handles partial construction.
        unsafe {
            if !self.old.is_invalid() {
                SelectObject(self.dc, self.old);
            }
            if !self.dc.is_invalid() {
                let _ = DeleteDC(self.dc);
            }
            let _ = DeleteObject(self.bitmap.into());
        }
    }
}

#[cfg(test)]
mod tests;
