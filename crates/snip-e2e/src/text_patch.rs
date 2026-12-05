//! The layout of `pattern.exe --text`: a white patch on the primary monitor with three
//! made-up lines of text and a QR code. `pattern.exe` paints from [`text_patch`] and the
//! harness reads the same layout, so the two cannot disagree.

use qrcodegen::{DataTooLong, QrCode, QrCodeEcc};
use snip_geometry::{Point, Rect};
use windows::Win32::Foundation::{COLORREF, SIZE};
use windows::Win32::Graphics::Gdi::{
    ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CLIP_DEFAULT_PRECIS,
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DEFAULT_CHARSET, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, FW_NORMAL, GdiFlush, GetTextExtentPoint32W, HFONT, OUT_DEFAULT_PRECIS,
    SelectObject, SetBkMode, SetTextColor, TRANSPARENT, TextOutW,
};

/// The URL the QR code holds.
pub const QR_URL: &str = "https://example.com/path?q=1";

/// The made-up e-mail address on the second line.
pub const EMAIL: &str = "anna.rossi@example.com";

/// The made-up phone number on the third line.
pub const PHONE: &str = "+39 090 555 0142";

/// The three lines, top to bottom. Made up; only [`EMAIL`] and [`PHONE`] look like contact
/// details.
pub const LINES: [&str; 3] = [
    "Notes from the spring review",
    "Write to anna.rossi@example.com",
    "Call +39 090 555 0142 after lunch",
];

/// The font face of the lines.
pub const FONT_NAME: &str = "Segoe UI";

/// The font's em height in pixels (passed to `CreateFontW` as `-FONT_PX`).
pub const FONT_PX: i32 = 32;

/// The distance from one line's top to the next one's.
pub const LINE_STEP: i32 = 56;

/// The side of one QR module in pixels.
pub const QR_MODULE_PX: i32 = 4;

/// The white margin around the QR code, in modules.
pub const QR_QUIET_MODULES: i32 = 4;

/// Space between the patch's edge and its contents.
const PAD: i32 = 24;

/// The patch's width.
const PATCH_W: i32 = 900;

/// One line of text and where it is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextLine {
    /// The text.
    pub text: &'static str,
    /// The top-left corner of the line's text cell, in screen coordinates (GDI's
    /// `TA_LEFT | TA_TOP` origin for `TextOutW`).
    pub origin: Point,
}

/// Where everything of `pattern.exe --text` is, in screen coordinates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextPatch {
    /// The white patch; everything below lies inside it.
    pub patch: Rect,
    /// The three lines, top to bottom.
    pub lines: [TextLine; 3],
    /// The font face.
    pub font_name: &'static str,
    /// The font's em height in pixels.
    pub font_px: i32,
    /// The QR code including its white quiet zone of [`QR_QUIET_MODULES`] modules.
    pub qr: Rect,
    /// The side of one QR module in pixels.
    pub qr_module_px: i32,
    /// The dark modules, each a square of `qr_module_px`.
    pub qr_dark: Vec<Rect>,
}

/// A pixel counts as ink in [`TextPatch::ink_box`] when its darkest channel is below this.
pub const INK_LEVEL: u8 = 128;

/// The font the lines are drawn in: [`FONT_NAME`] at [`FONT_PX`], greyscale antialiased.
/// `pattern.exe` draws with it and [`TextPatch::ink_box`] measures with it. The caller
/// deletes it (`DeleteObject`).
pub fn line_font() -> HFONT {
    let face: Vec<u16> = FONT_NAME.encode_utf16().chain([0]).collect();
    // SAFETY: `face` is a NUL-terminated string that outlives the call.
    unsafe {
        CreateFontW(
            -FONT_PX,
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            ANTIALIASED_QUALITY,
            0,
            windows::core::PCWSTR(face.as_ptr()),
        )
    }
}

impl TextPatch {
    /// The box round the ink of `part` on the line that holds it, in screen coordinates:
    /// the line is drawn as `pattern.exe` draws it (black [`line_font`] text on white, in a
    /// memory bitmap, never on the screen), and the box holds every pixel darker than
    /// [`INK_LEVEL`] between the advances before and after `part`. `None` when no line
    /// holds `part`, it has no ink, or GDI fails.
    pub fn ink_box(&self, part: &str) -> Option<Rect> {
        /// Room round the line for glyphs that reach past their cell.
        const MARGIN: i32 = 8;
        let line = self.lines.iter().find(|l| l.text.contains(part))?;
        let start = line.text.find(part)?;
        let utf16 = |s: &str| -> Vec<u16> { s.encode_utf16().collect() };
        let (all, before, through) = (
            utf16(line.text),
            utf16(&line.text[..start]),
            utf16(&line.text[..start + part.len()]),
        );
        // SAFETY: the DC, font and bitmap are made, used and deleted here, each selected
        // out before it is deleted; `bits` holds `w * h` 32-bit pixels as `info` describes,
        // read only after GdiFlush.
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return None;
            }
            let font = line_font();
            let old_font = SelectObject(dc, font.into());
            let extent = |s: &[u16]| {
                let mut size = SIZE::default();
                GetTextExtentPoint32W(dc, s, &mut size)
                    .as_bool()
                    .then_some(size)
            };
            let sizes = (extent(&all), extent(&before), extent(&through));
            let mut found = None;
            if let (Some(line_size), Some(x0), Some(x1)) = sizes {
                let (w, h) = (line_size.cx + 2 * MARGIN, line_size.cy + 2 * MARGIN);
                let info = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: w,
                        biHeight: -h,
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let mut bits = std::ptr::null_mut();
                if let Ok(bitmap) =
                    CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0)
                    && !bits.is_null()
                {
                    let old_bitmap = SelectObject(dc, bitmap.into());
                    let pixels =
                        std::slice::from_raw_parts_mut(bits.cast::<u8>(), (w * h * 4) as usize);
                    pixels.fill(255);
                    SetBkMode(dc, TRANSPARENT);
                    SetTextColor(dc, COLORREF(0));
                    let _ = TextOutW(dc, MARGIN, MARGIN, &all);
                    let _ = GdiFlush();
                    let mut ink: Option<Rect> = None;
                    for y in 0..h {
                        for x in MARGIN + x0.cx..(MARGIN + x1.cx).min(w) {
                            let i = ((y * w + x) * 4) as usize;
                            let darkest = pixels[i..i + 3].iter().copied().min().unwrap_or(255);
                            if darkest < INK_LEVEL {
                                let r = ink.get_or_insert(Rect {
                                    left: x,
                                    top: y,
                                    right: x + 1,
                                    bottom: y + 1,
                                });
                                r.left = r.left.min(x);
                                r.top = r.top.min(y);
                                r.right = r.right.max(x + 1);
                                r.bottom = r.bottom.max(y + 1);
                            }
                        }
                    }
                    found =
                        ink.map(|r| r.translate(line.origin.x - MARGIN, line.origin.y - MARGIN));
                    SelectObject(dc, old_bitmap);
                    let _ = DeleteObject(bitmap.into());
                }
            }
            SelectObject(dc, old_font);
            let _ = DeleteObject(font.into());
            let _ = DeleteDC(dc);
            found
        }
    }
}

/// The layout for a primary monitor at `primary` (screen coordinates): the patch sits
/// 120 pixels from the left and two thirds of the way down, clear of the spots `--menu`
/// (200,200) and `--tooltip` (600,200) use and below the row of `--windows`.
pub fn text_patch(primary: Rect) -> Result<TextPatch, DataTooLong> {
    let code = QrCode::encode_text(QR_URL, QrCodeEcc::Medium)?;
    let n = code.size();
    let qr_side = (n + 2 * QR_QUIET_MODULES) * QR_MODULE_PX;
    let text_h = (LINES.len() as i32 - 1) * LINE_STEP + FONT_PX * 3 / 2;
    let left = primary.left + 120;
    let top = primary.top + (primary.bottom - primary.top) * 2 / 3;
    let patch = Rect {
        left,
        top,
        right: left + PATCH_W,
        bottom: top + 2 * PAD + text_h.max(qr_side),
    };
    let qr = Rect {
        left: patch.right - PAD - qr_side,
        top: patch.top + PAD,
        right: patch.right - PAD,
        bottom: patch.top + PAD + qr_side,
    };
    let lines = std::array::from_fn(|i| TextLine {
        text: LINES[i],
        origin: Point {
            x: patch.left + PAD,
            y: patch.top + PAD + i as i32 * LINE_STEP,
        },
    });
    let code_left = qr.left + QR_QUIET_MODULES * QR_MODULE_PX;
    let code_top = qr.top + QR_QUIET_MODULES * QR_MODULE_PX;
    let mut qr_dark = Vec::new();
    for y in 0..n {
        for x in 0..n {
            if code.get_module(x, y) {
                let (l, t) = (code_left + x * QR_MODULE_PX, code_top + y * QR_MODULE_PX);
                qr_dark.push(Rect {
                    left: l,
                    top: t,
                    right: l + QR_MODULE_PX,
                    bottom: t + QR_MODULE_PX,
                });
            }
        }
    }
    Ok(TextPatch {
        patch,
        lines,
        font_name: FONT_NAME,
        font_px: FONT_PX,
        qr,
        qr_module_px: QR_MODULE_PX,
        qr_dark,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inside(outer: &Rect, inner: &Rect) -> bool {
        inner.left >= outer.left
            && inner.top >= outer.top
            && inner.right <= outer.right
            && inner.bottom <= outer.bottom
    }

    #[test]
    fn text_patch_fits_a_1920_by_1080_primary_monitor() {
        let primary = Rect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let t = text_patch(primary).expect("the URL fits a QR code");
        assert!(inside(&primary, &t.patch), "{:?}", t.patch);
        assert!(inside(&t.patch, &t.qr), "{:?} {:?}", t.patch, t.qr);
        let quiet = QR_QUIET_MODULES * t.qr_module_px;
        let code = Rect {
            left: t.qr.left + quiet,
            top: t.qr.top + quiet,
            right: t.qr.right - quiet,
            bottom: t.qr.bottom - quiet,
        };
        assert!(!t.qr_dark.is_empty());
        assert!(t.qr_dark.iter().all(|m| inside(&code, m)));
        // Clear of the menu and the tooltip, and below the `--windows` row (42 % to 62 %).
        for spot in [Point { x: 200, y: 200 }, Point { x: 600, y: 200 }] {
            assert!(!t.patch.contains(spot));
        }
        assert!(t.patch.top >= 1080 * 62 / 100);
        // Each line's cell (Segoe UI's cell is about 1.35 em high, a character at most about
        // 0.6 em wide) stays inside the patch, left of the QR code.
        for line in &t.lines {
            let cell = Rect {
                left: line.origin.x,
                top: line.origin.y,
                right: line.origin.x + line.text.len() as i32 * t.font_px * 6 / 10,
                bottom: line.origin.y + t.font_px * 3 / 2,
            };
            assert!(inside(&t.patch, &cell), "{line:?}");
            assert!(cell.right <= t.qr.left, "{line:?}");
        }
        assert!(t.lines.iter().any(|l| l.text.contains(EMAIL)));
        assert!(t.lines.iter().any(|l| l.text.contains(PHONE)));
    }

    #[test]
    fn the_email_and_phone_ink_boxes_lie_on_their_lines_left_to_right() {
        let primary = Rect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let t = text_patch(primary).unwrap();
        for (part, line) in [(EMAIL, &t.lines[1]), (PHONE, &t.lines[2])] {
            let ink = t.ink_box(part).expect("ink");
            let cell = Rect {
                left: line.origin.x,
                top: line.origin.y,
                right: t.qr.left,
                bottom: line.origin.y + t.font_px * 3 / 2,
            };
            assert!(inside(&cell, &ink), "{part}: {ink:?} {cell:?}");
            // Wider than a narrow character per letter, taller than half the em.
            assert!(
                ink.width() as i32 > part.len() as i32 * t.font_px / 4,
                "{ink:?}"
            );
            assert!(ink.height() as i32 > t.font_px / 2, "{ink:?}");
            // After the line's first word.
            assert!(ink.left > line.origin.x + t.font_px, "{ink:?}");
        }
        assert_eq!(t.ink_box("not on any line"), None);
    }
}
