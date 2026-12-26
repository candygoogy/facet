//! The demo backdrop (`pattern.exe --demo`): a calm desktop drawn here, nothing taken from
//! elsewhere. A soft gradient wallpaper over every monitor; on the primary one a taskbar,
//! a notes window (headline, bar chart, a paragraph to select, mark up and read), a photo
//! window (a lake drawn with gradients) and a small "Live visitors" card whose line moves
//! gently, for the recording take.
//!
//! Everything is laid out in DIPs on the primary monitor ([`DemoLayout`]), so the harness
//! aims at the same places the backdrop paints. Shapes are drawn per pixel with smooth
//! edges; text with GDI, greyscale antialiased, into the same memory bitmap.

use snip_geometry::Rect;
use windows::Win32::Foundation::{COLORREF, SIZE};
use windows::Win32::Graphics::Gdi::{
    ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CLIP_DEFAULT_PRECIS,
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DEFAULT_CHARSET, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, GdiFlush, GetTextExtentPoint32W, GetTextFaceW, HBITMAP, HDC, HGDIOBJ,
    OUT_DEFAULT_PRECIS, SelectObject, SetBkMode, SetTextColor, TRANSPARENT, TextOutW,
};

/// The font of every text on the backdrop (Windows 11's UI font).
const FONT: &str = "Segoe UI Variable Text";
/// Its display cut, for the headline and the big number.
const FONT_DISPLAY: &str = "Segoe UI Variable Display";
/// Windows 11's icon font, which its caption buttons are drawn from.
const FONT_ICONS: &str = "Segoe Fluent Icons";
/// Windows 11's caption glyphs (Segoe Fluent Icons): minimise, maximise, close.
const CAPTION_GLYPHS: [char; 3] = ['\u{E921}', '\u{E922}', '\u{E8BB}'];

/// The paragraph of the notes window: what the Text extractor take reads.
pub const PARAGRAPH: [&str; 3] = [
    "Sign-ups grew 18% after the new onboarding flow went live.",
    "Support tickets fell by a third, and exports run twice as fast.",
    "Next up: offline mode and shared folders for teams.",
];

/// The headline of the notes window.
pub const HEADLINE: &str = "Spring launch plan";

/// Where the backdrop's parts are on the screen, physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DemoLayout {
    /// The primary monitor.
    pub monitor: Rect,
    /// Its scale, percent.
    pub scale: u32,
    /// The taskbar along its bottom.
    pub taskbar: Rect,
    /// The notes window.
    pub notes: Rect,
    /// Its headline's line.
    pub headline: Rect,
    /// Its chart card.
    pub chart: Rect,
    /// Its paragraph's lines.
    pub paragraph: Rect,
    /// The photo window.
    pub photo: Rect,
    /// The picture inside it.
    pub picture: Rect,
    /// The "Live visitors" card, whose line moves.
    pub widget: Rect,
}

impl DemoLayout {
    /// The layout on the primary monitor `monitor` at `scale` percent.
    pub fn new(monitor: Rect, scale: u32) -> DemoLayout {
        let k = f64::from(scale.max(100)) / 100.0;
        let (w, h) = (
            f64::from(monitor.right - monitor.left) / k,
            f64::from(monitor.bottom - monitor.top) / k,
        );
        // DIPs on the monitor to screen pixels.
        let at = |x: f64, y: f64, rw: f64, rh: f64| Rect {
            left: monitor.left + (x * k).round() as i32,
            top: monitor.top + (y * k).round() as i32,
            right: monitor.left + ((x + rw) * k).round() as i32,
            bottom: monitor.top + ((y + rh) * k).round() as i32,
        };
        let taskbar = at(0.0, h - 48.0, w, 48.0);
        let (nx, ny) = ((0.09 * w).round(), (0.09 * h).round());
        // Title bar, eyebrow, headline, gap; then the chart; gap, paragraph, bottom margin.
        let (above, below) = (40.0 + 44.0 + 40.0 + 20.0, 24.0 + 3.0 * 24.0 + 36.0);
        let chart_h = (0.7 * h - above - below).clamp(120.0, 230.0);
        let (nw, nh) = (760f64.min(0.5 * w), above + chart_h + below);
        let notes = at(nx, ny, nw, nh);
        let pad = 32.0;
        let headline = at(nx + pad, ny + 40.0 + 44.0, nw - 2.0 * pad, 40.0);
        let chart = at(
            nx + pad,
            ny + 40.0 + 44.0 + 40.0 + 20.0,
            nw - 2.0 * pad,
            chart_h,
        );
        let paragraph = at(
            nx + pad,
            ny + 40.0 + 44.0 + 40.0 + 20.0 + chart_h + 24.0,
            nw - 2.0 * pad,
            3.0 * 24.0,
        );
        let px = nx + nw + 40.0;
        let pw = 420f64.min(w - px - 0.05 * w).max(200.0);
        let photo = at(px, (0.14 * h).round(), pw, pw * 0.72);
        let picture = at(
            px + 1.0,
            (0.14 * h).round() + 40.0,
            pw - 2.0,
            pw * 0.72 - 41.0,
        );
        let widget = at(px, (0.14 * h).round() + pw * 0.72 + 24.0, pw, 150.0);
        DemoLayout {
            monitor,
            scale: scale.max(100),
            taskbar,
            notes,
            headline,
            chart,
            paragraph,
            photo,
            picture,
            widget,
        }
    }

    fn k(&self) -> f64 {
        f64::from(self.scale) / 100.0
    }

    fn dip(&self, v: f64) -> f64 {
        v * self.k()
    }

    /// The lake, ridge, sky and sun in the photo. The ridge cuts through the magnifier's
    /// grid, and the last point is in the part of the sun above the hills.
    pub fn picker_path(&self) -> [(i32, i32); 4] {
        let p = self.picture;
        [(23, 80), (38, 50), (22, 20), (68, 34)].map(|(x, y)| {
            (
                p.left + (p.right - p.left) * x / 100,
                p.top + (p.bottom - p.top) * y / 100,
            )
        })
    }

    /// Parts of the notes that the demo exposes as child windows for Rectangle mode.
    pub fn note_parts(&self) -> [Rect; 3] {
        [self.headline, self.chart, self.paragraph]
    }
}

// ---------- Colours ----------

/// A colour, 0 to 1 per channel.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Rgb(f64, f64, f64);

fn hex(v: u32) -> Rgb {
    Rgb(
        f64::from((v >> 16) & 255) / 255.0,
        f64::from((v >> 8) & 255) / 255.0,
        f64::from(v & 255) / 255.0,
    )
}

fn mix(a: Rgb, b: Rgb, t: f64) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    Rgb(
        a.0 + (b.0 - a.0) * t,
        a.1 + (b.1 - a.1) * t,
        a.2 + (b.2 - a.2) * t,
    )
}

fn smoothstep(e0: f64, e1: f64, x: f64) -> f64 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// The wallpaper's colour at `x`, `y` (0 to 1 across the primary monitor; beyond it on the
/// others, where the gradient carries on).
fn wallpaper(x: f64, y: f64) -> Rgb {
    let s = (0.62 * x + 0.38 * y).clamp(0.0, 1.0);
    let base = if s < 0.55 {
        mix(hex(0x24357f), hex(0x4f63c9), s / 0.55)
    } else {
        mix(hex(0x4f63c9), hex(0x9b84d6), (s - 0.55) / 0.45)
    };
    let blob = |cx: f64, cy: f64, r: f64| {
        let d = ((x - cx) * 1.6).hypot(y - cy) / r;
        1.0 - smoothstep(0.0, 1.0, d)
    };
    let pink = mix(base, hex(0xf1b6d6), 0.55 * blob(0.82, 0.18, 0.75));
    mix(pink, hex(0x72c6ea), 0.40 * blob(0.12, 0.95, 0.65))
}

// ---------- The canvas ----------

/// A memory bitmap (top-down BGRA) standing for the screen area `area`, with a GDI DC for
/// text. Dropped, it frees both.
pub struct Canvas {
    area: Rect,
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
}

impl Canvas {
    /// A canvas for the screen area `area` (not empty).
    pub fn new(area: Rect) -> Result<Canvas, String> {
        let (w, h) = (area.right - area.left, area.bottom - area.top);
        if w <= 0 || h <= 0 {
            return Err("empty canvas".to_owned());
        }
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
        // SAFETY: the DC and bitmap are owned by the canvas and freed in `drop`; `bits` is
        // the DIB section's memory, `w * h * 4` bytes, valid while the bitmap lives.
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return Err("CreateCompatibleDC failed".to_owned());
            }
            let mut bits = std::ptr::null_mut();
            let bitmap = match CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0)
            {
                Ok(b) if !bits.is_null() => b,
                _ => {
                    let _ = DeleteDC(dc);
                    return Err("CreateDIBSection failed".to_owned());
                }
            };
            let old = SelectObject(dc, bitmap.into());
            SetBkMode(dc, TRANSPARENT);
            Ok(Canvas {
                area,
                dc,
                bitmap,
                old,
                bits: bits.cast(),
            })
        }
    }

    /// The screen area it stands for.
    pub fn area(&self) -> Rect {
        self.area
    }

    fn size(&self) -> (i32, i32) {
        (
            self.area.right - self.area.left,
            self.area.bottom - self.area.top,
        )
    }

    /// The pixels, top-down BGRA. GDI's drawing is flushed first.
    pub fn pixels(&mut self) -> &mut [u8] {
        let (w, h) = self.size();
        // SAFETY: flushes this thread's GDI batch; the DIB section holds `w * h` 32-bit
        // pixels and lives as long as `self`, borrowed mutably here.
        unsafe {
            let _ = GdiFlush();
            std::slice::from_raw_parts_mut(self.bits, (w * h * 4) as usize)
        }
    }

    /// Calls `paint(x, y)` for every pixel of the screen rectangle `r` inside the canvas
    /// (pixel centres at `x + 0.5`), blending the colour and coverage it returns.
    fn shade(&mut self, r: Rect, mut paint: impl FnMut(f64, f64) -> Option<(Rgb, f64)>) {
        let a = self.area;
        let (left, top) = (r.left.max(a.left), r.top.max(a.top));
        let (right, bottom) = (r.right.min(a.right), r.bottom.min(a.bottom));
        if left >= right || top >= bottom {
            return;
        }
        let w = self.size().0;
        let px = self.pixels();
        for y in top..bottom {
            let row = ((y - a.top) * w) as usize;
            for x in left..right {
                let Some((c, alpha)) = paint(f64::from(x) + 0.5, f64::from(y) + 0.5) else {
                    continue;
                };
                let alpha = alpha.clamp(0.0, 1.0);
                if alpha <= 0.0 {
                    continue;
                }
                let i = (row + (x - a.left) as usize) * 4;
                let blend = |dst: u8, src: f64| {
                    (f64::from(dst) + (src * 255.0 - f64::from(dst)) * alpha).round() as u8
                };
                px[i] = blend(px[i], c.2);
                px[i + 1] = blend(px[i + 1], c.1);
                px[i + 2] = blend(px[i + 2], c.0);
                px[i + 3] = 255;
            }
        }
    }

    /// Text `s` at the screen point `x`, `y` (its cell's top-left), `size` pixels tall, in
    /// `weight` (400 regular, 600 semibold), colour `c`. Returns its advance width.
    #[allow(
        clippy::too_many_arguments,
        reason = "a text's place, size, weight, face and colour, each given at every call"
    )]
    fn text(&mut self, s: &str, x: i32, y: i32, size: f64, weight: i32, face: &str, c: Rgb) -> i32 {
        let face: Vec<u16> = face.encode_utf16().chain([0]).collect();
        let text: Vec<u16> = s.encode_utf16().collect();
        let to = |v: f64| (v * 255.0).round() as u32;
        // SAFETY: `face` and `text` outlive the calls; the font is selected out before it
        // is deleted.
        unsafe {
            let font = CreateFontW(
                -(size.round() as i32),
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                ANTIALIASED_QUALITY,
                0,
                windows::core::PCWSTR(face.as_ptr()),
            );
            let old = SelectObject(self.dc, font.into());
            SetTextColor(
                self.dc,
                COLORREF(to(c.0) | (to(c.1) << 8) | (to(c.2) << 16)),
            );
            let _ = TextOutW(self.dc, x - self.area.left, y - self.area.top, &text);
            let mut extent = SIZE::default();
            let _ = GetTextExtentPoint32W(self.dc, &text, &mut extent);
            SelectObject(self.dc, old);
            let _ = DeleteObject(font.into());
            extent.cx
        }
    }

    /// The glyph `g` of [`FONT_ICONS`] in an em box `size` pixels square whose top-left is
    /// `x`, `y`, colour `c` (its caption glyphs fill that box, as Windows 11 draws them at
    /// 10 DIPs). False, with nothing drawn, where the font is not installed.
    fn icon(&mut self, g: char, x: i32, y: i32, size: f64, c: Rgb) -> bool {
        let face: Vec<u16> = FONT_ICONS.encode_utf16().chain([0]).collect();
        let mut buf = [0_u16; 2];
        let text: &[u16] = g.encode_utf16(&mut buf);
        let to = |v: f64| (v * 255.0).round() as u32;
        // SAFETY: `face`, `text` and `got` outlive the calls; the font is selected out before
        // it is deleted.
        unsafe {
            let font = CreateFontW(
                -(size.round() as i32),
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                ANTIALIASED_QUALITY,
                0,
                windows::core::PCWSTR(face.as_ptr()),
            );
            let old = SelectObject(self.dc, font.into());
            // GDI puts another face in when the one asked for is missing.
            let mut got = [0_u16; 64];
            let _ = GetTextFaceW(self.dc, Some(&mut got));
            let len = got.iter().position(|&u| u == 0).unwrap_or(got.len());
            let found = String::from_utf16_lossy(&got[..len]).eq_ignore_ascii_case(FONT_ICONS);
            if found {
                SetTextColor(
                    self.dc,
                    COLORREF(to(c.0) | (to(c.1) << 8) | (to(c.2) << 16)),
                );
                let _ = TextOutW(self.dc, x - self.area.left, y - self.area.top, text);
            }
            SelectObject(self.dc, old);
            let _ = DeleteObject(font.into());
            found
        }
    }

    /// Makes every pixel opaque (GDI's text clears the alpha byte of what it touches).
    fn opaque(&mut self) {
        for p in self.pixels().as_chunks_mut::<4>().0 {
            p[3] = 255;
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: the objects were made in `new` and are freed once, the bitmap selected out
        // first.
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

// ---------- Shapes ----------

/// The signed distance from `x`, `y` to a rounded rectangle (negative inside).
fn rounded_distance(r: &RectF, radius: f64, x: f64, y: f64) -> f64 {
    let (cx, cy) = ((r.0 + r.2) / 2.0, (r.1 + r.3) / 2.0);
    let (hw, hh) = ((r.2 - r.0) / 2.0 - radius, (r.3 - r.1) / 2.0 - radius);
    let (qx, qy) = ((x - cx).abs() - hw, (y - cy).abs() - hh);
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - radius
}

/// A rectangle with fractional edges: left, top, right, bottom.
#[derive(Debug, Clone, Copy)]
struct RectF(f64, f64, f64, f64);

impl RectF {
    fn of(r: Rect) -> RectF {
        RectF(
            f64::from(r.left),
            f64::from(r.top),
            f64::from(r.right),
            f64::from(r.bottom),
        )
    }

    fn grown(self, by: f64) -> Rect {
        Rect {
            left: (self.0 - by).floor() as i32,
            top: (self.1 - by).floor() as i32,
            right: (self.2 + by).ceil() as i32,
            bottom: (self.3 + by).ceil() as i32,
        }
    }
}

/// A rounded rectangle filled by `fill(x, y)`, its edge smooth, at opacity `alpha`.
fn rounded(c: &mut Canvas, r: RectF, radius: f64, alpha: f64, fill: impl Fn(f64, f64) -> Rgb) {
    c.shade(r.grown(1.0), |x, y| {
        let cover = (0.5 - rounded_distance(&r, radius, x, y)).clamp(0.0, 1.0);
        (cover > 0.0).then(|| (fill(x, y), cover * alpha))
    });
}

/// A soft shadow under the rounded rectangle `r`, `blur` pixels wide, dropped by `drop`.
fn shadow(c: &mut Canvas, r: RectF, radius: f64, blur: f64, drop: f64, alpha: f64) {
    let s = RectF(r.0, r.1 + drop, r.2, r.3 + drop);
    c.shade(s.grown(blur + 1.0), |x, y| {
        let d = rounded_distance(&s, radius, x, y);
        let a = 1.0 - smoothstep(-blur * 0.3, blur, d);
        (a > 0.0).then_some((Rgb(0.04, 0.05, 0.12), a * alpha))
    });
}

/// A window: shadow, white body with a hairline edge, a title bar with `title` and the
/// three caption glyphs. Returns its client area's top in screen pixels.
fn window(c: &mut Canvas, l: &DemoLayout, r: Rect, title: &str) -> f64 {
    let f = RectF::of(r);
    let radius = l.dip(8.0);
    shadow(c, f, radius, l.dip(28.0), l.dip(10.0), 0.38);
    rounded(
        c,
        RectF(f.0 - 1.0, f.1 - 1.0, f.2 + 1.0, f.3 + 1.0),
        radius + 1.0,
        0.18,
        |_, _| hex(0x10142a),
    );
    rounded(c, f, radius, 1.0, |_, _| hex(0xfbfbfd));
    let bar = f.1 + l.dip(40.0);
    // The title bar, a touch greyer, then a hairline under it.
    c.shade(
        Rect {
            top: r.top,
            bottom: bar.round() as i32,
            ..r
        },
        |x, y| {
            let inside = rounded_distance(&f, radius, x, y) < -0.5;
            inside.then_some((hex(0xf1f2f6), 1.0))
        },
    );
    c.shade(
        Rect {
            left: r.left,
            right: r.right,
            top: bar.round() as i32,
            bottom: bar.round() as i32 + l.k().round().max(1.0) as i32,
        },
        |_, _| Some((hex(0xe3e5ec), 1.0)),
    );
    let ty = f.1 + l.dip(12.0);
    c.text(
        title,
        (f.0 + l.dip(16.0)).round() as i32,
        ty.round() as i32,
        l.dip(12.0),
        400,
        FONT,
        hex(0x45475a),
    );
    // Minimise, maximise, close: Windows 11's own glyphs, 10 DIPs (thin strokes, the
    // maximise's corners rounded). Drawn the same way where its icon font is missing.
    let (gy, g) = (f.1 + l.dip(20.0), l.dip(5.0));
    let xs = [f.2 - l.dip(126.0), f.2 - l.dip(80.0), f.2 - l.dip(34.0)];
    let ink = hex(0x4a4c5e);
    let size = 2.0 * g;
    let drawn = xs.iter().zip(CAPTION_GLYPHS).all(|(&x, glyph)| {
        c.icon(
            glyph,
            (x - g).round() as i32,
            (gy - g).round() as i32,
            size,
            ink,
        )
    });
    if !drawn {
        caption_strokes(c, l, xs, gy, g, ink);
    }
    bar
}

/// The caption glyphs as strokes, `g` from their centres at `xs` and `gy`, for a system
/// without Segoe Fluent Icons: a line, a square with rounded corners, a cross.
fn caption_strokes(c: &mut Canvas, l: &DemoLayout, xs: [f64; 3], gy: f64, g: f64, ink: Rgb) {
    let stroke = l.k().max(1.0);
    let line = |c: &mut Canvas, a: (f64, f64), b: (f64, f64)| {
        let seg = RectF(a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1));
        c.shade(seg.grown(stroke + 1.0), |x, y| {
            let d = segment_distance(a, b, x, y);
            let cover = (stroke / 2.0 + 0.5 - d).clamp(0.0, 1.0);
            (cover > 0.0).then_some((ink, cover))
        });
    };
    line(c, (xs[0] - g, gy), (xs[0] + g, gy));
    // The square's centre line, its outer corners rounded by 1.5 DIPs as Windows 11's.
    let inset = stroke / 2.0;
    let square = RectF(
        xs[1] - g + inset,
        gy - g + inset,
        xs[1] + g - inset,
        gy + g - inset,
    );
    let radius = (l.dip(1.5) - inset).max(0.0);
    c.shade(square.grown(stroke + 1.0), |x, y| {
        let d = rounded_distance(&square, radius, x, y).abs();
        let cover = (stroke / 2.0 + 0.5 - d).clamp(0.0, 1.0);
        (cover > 0.0).then_some((ink, cover))
    });
    line(c, (xs[2] - g, gy - g), (xs[2] + g, gy + g));
    line(c, (xs[2] - g, gy + g), (xs[2] + g, gy - g));
}

fn segment_distance(a: (f64, f64), b: (f64, f64), x: f64, y: f64) -> f64 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = dx * dx + dy * dy;
    let t = if len2 > 0.0 {
        (((x - a.0) * dx + (y - a.1) * dy) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (x - a.0 - t * dx).hypot(y - a.1 - t * dy)
}

// ---------- The scene ----------

/// Paints the backdrop into `c`: the wallpaper wherever the canvas lies, and on the
/// primary monitor of `l` the taskbar and the windows; the card's line at time `t` seconds.
/// Only the canvas's own area is worked on, so a canvas over [`DemoLayout::widget`] alone
/// is how the moving card is repainted.
pub fn paint(c: &mut Canvas, l: &DemoLayout, t: f64) {
    let m = l.monitor;
    let (mw, mh) = (f64::from(m.right - m.left), f64::from(m.bottom - m.top));
    c.shade(c.area(), |x, y| {
        let w = wallpaper((x - f64::from(m.left)) / mw, (y - f64::from(m.top)) / mh);
        Some((w, 1.0))
    });
    taskbar(c, l);
    notes(c, l);
    photo(c, l);
    widget(c, l, t);
    c.opaque();
}

fn taskbar(c: &mut Canvas, l: &DemoLayout) {
    let r = l.taskbar;
    c.shade(r, |_, _| Some((hex(0x1c1f2e), 0.82)));
    c.shade(
        Rect {
            bottom: r.top + l.k().round().max(1.0) as i32,
            ..r
        },
        |_, _| Some((hex(0xffffff), 0.10)),
    );
    // Six app tiles, centred, each a small gradient square.
    let tiles = [
        (0x5b8def, 0x3b5bdb),
        (0xffc55c, 0xf08c2e),
        (0x63d3a6, 0x1f9d74),
        (0xb18cf0, 0x7a52d6),
        (0xff8fa3, 0xe0526e),
        (0x7fd3f5, 0x2b9bd0),
    ];
    let size = l.dip(26.0);
    let gap = l.dip(14.0);
    let total = tiles.len() as f64 * size + (tiles.len() - 1) as f64 * gap;
    let cx = f64::from(r.left + r.right) / 2.0;
    let cy = f64::from(r.top + r.bottom) / 2.0;
    for (i, (a, b)) in tiles.into_iter().enumerate() {
        let x = cx - total / 2.0 + i as f64 * (size + gap);
        let f = RectF(x, cy - size / 2.0, x + size, cy + size / 2.0);
        rounded(c, f, l.dip(6.0), 1.0, |_, y| {
            mix(hex(a), hex(b), (y - f.1) / size)
        });
    }
    let right = f64::from(r.right) - l.dip(20.0);
    let size = l.dip(12.0);
    for (k, s) in ["10:24", "5 Dec 2026"].into_iter().enumerate() {
        let y = f64::from(r.top) + l.dip(7.0 + 17.0 * k as f64);
        // Right-aligned: drawn off the canvas first to learn its width.
        let w = measure(c, s, size, 400);
        c.text(
            s,
            (right - f64::from(w)).round() as i32,
            y.round() as i32,
            size,
            400,
            FONT,
            hex(0xf2f3f8),
        );
    }
}

/// The advance width of `s` in [`FONT`] at `size` and `weight`.
fn measure(c: &mut Canvas, s: &str, size: f64, weight: i32) -> i32 {
    // Drawn far outside the canvas: only the width is wanted.
    c.text(
        s,
        -1_000_000,
        -1_000_000,
        size,
        weight,
        FONT,
        Rgb(0.0, 0.0, 0.0),
    )
}

fn notes(c: &mut Canvas, l: &DemoLayout) {
    window(c, l, l.notes, "Launch notes");
    let x = l.headline.left;
    c.text(
        "PROJECT AURORA",
        x,
        l.headline.top - l.dip(22.0).round() as i32,
        l.dip(11.0),
        600,
        FONT,
        hex(0x4f63c9),
    );
    c.text(
        HEADLINE,
        x,
        l.headline.top,
        l.dip(30.0),
        600,
        FONT_DISPLAY,
        hex(0x1b1c26),
    );
    // The chart: a pale card, gridlines, six bars with their months.
    let f = RectF::of(l.chart);
    rounded(c, f, l.dip(8.0), 1.0, |_, _| hex(0xf2f4fb));
    let inner = RectF(
        f.0 + l.dip(24.0),
        f.1 + l.dip(20.0),
        f.2 - l.dip(24.0),
        f.3 - l.dip(30.0),
    );
    for g in 0..4 {
        let y = inner.1 + (inner.3 - inner.1) * f64::from(g) / 3.0;
        c.shade(
            Rect {
                left: inner.0.round() as i32,
                right: inner.2.round() as i32,
                top: y.round() as i32,
                bottom: y.round() as i32 + l.k().round().max(1.0) as i32,
            },
            |_, _| Some((hex(0xdfe3ef), 1.0)),
        );
    }
    let values = [0.42, 0.55, 0.48, 0.71, 0.83, 0.96];
    let months = ["Jan", "Feb", "Mar", "Apr", "May", "Jun"];
    let slot = (inner.2 - inner.0) / values.len() as f64;
    let bw = slot * 0.46;
    for (i, v) in values.into_iter().enumerate() {
        let x = inner.0 + slot * (i as f64 + 0.5) - bw / 2.0;
        let top = inner.3 - (inner.3 - inner.1) * v;
        let bar = RectF(x, top, x + bw, inner.3);
        let (a, b) = if i == values.len() - 1 {
            (0xb18cf0, 0x7a52d6)
        } else {
            (0x7c9cf5, 0x4f63c9)
        };
        rounded(c, bar, l.dip(4.0), 1.0, |_, y| {
            mix(hex(a), hex(b), (y - bar.1) / (bar.3 - bar.1).max(1.0))
        });
        let label = months[i];
        let w = f64::from(measure(c, label, l.dip(11.0), 400));
        c.text(
            label,
            (x + bw / 2.0 - w / 2.0).round() as i32,
            (inner.3 + l.dip(8.0)).round() as i32,
            l.dip(11.0),
            400,
            FONT,
            hex(0x6b6e80),
        );
    }
    for (i, line) in PARAGRAPH.iter().enumerate() {
        c.text(
            line,
            l.paragraph.left,
            l.paragraph.top + (l.dip(24.0) * i as f64).round() as i32,
            l.dip(15.0),
            400,
            FONT,
            hex(0x353746),
        );
    }
}

fn photo(c: &mut Canvas, l: &DemoLayout) {
    window(c, l, l.photo, "lake.png");
    let p = RectF::of(l.picture);
    let (pw, ph) = (p.2 - p.0, p.3 - p.1);
    let radius = l.dip(8.0);
    // Only the bottom corners are round: the picture hangs from the title bar.
    let body = RectF(p.0, p.1 - radius, p.2, p.3);
    let ridge = |x: f64, far: bool| {
        let u = (x - p.0) / pw;
        let (amp, base, f1, f2) = if far {
            (0.16, 0.50, 7.0, 13.0)
        } else {
            (0.12, 0.62, 5.0, 17.0)
        };
        p.1 + ph * (base - amp * ((u * f1).sin() * 0.6 + (u * f2 + 1.3).sin() * 0.4).abs())
    };
    let horizon = p.1 + ph * 0.66;
    c.shade(l.picture, |x, y| {
        if rounded_distance(&body, radius, x, y) > 0.5 || y < p.1 {
            return None;
        }
        let v = (y - p.1) / ph;
        let mut col = if y < horizon {
            mix(hex(0x7fa8ee), hex(0xf6cfb0), v / 0.66)
        } else {
            let ripple = ((y - horizon) * 0.35 / l.k()).sin() * 0.04;
            mix(
                hex(0x6c86cf),
                hex(0x3d4f8f),
                (y - horizon) / (p.3 - horizon) + ripple,
            )
        };
        // The sun, half behind the far hills.
        let (sx, sy, sr) = (p.0 + pw * 0.68, p.1 + ph * 0.40, ph * 0.11);
        let sd = (x - sx).hypot(y - sy);
        if y < horizon {
            col = mix(
                col,
                hex(0xffe2a3),
                0.35 * (1.0 - smoothstep(sr, sr * 3.0, sd)),
            );
            col = mix(col, hex(0xfff1c9), (sr - sd + 0.5).clamp(0.0, 1.0));
        }
        let far = ridge(x, true);
        col = mix(col, hex(0x6a78b8), (y - far + 0.5).clamp(0.0, 1.0));
        let near = ridge(x, false);
        col = mix(col, hex(0x3a4785), (y - near + 0.5).clamp(0.0, 1.0));
        if y >= horizon {
            let water = (y - horizon + 0.5).clamp(0.0, 1.0);
            let ripple = ((y - horizon) * 0.35 / l.k()).sin() * 0.04;
            let w = mix(
                hex(0x7d97d8),
                hex(0x34457f),
                (y - horizon) / (p.3 - horizon) + ripple,
            );
            // The sun's path on the water.
            let glint = (1.0 - smoothstep(0.0, sr * 1.2, (x - sx).abs()))
                * (0.5 + 0.5 * ((y - horizon) / l.k() * 0.9).sin()).powi(4);
            col = mix(col, mix(w, hex(0xffe9b8), 0.6 * glint), water);
        }
        let cover = (0.5 - rounded_distance(&body, radius, x, y)).clamp(0.0, 1.0);
        Some((col, cover))
    });
}

fn widget(c: &mut Canvas, l: &DemoLayout, t: f64) {
    let f = RectF::of(l.widget);
    let radius = l.dip(8.0);
    shadow(c, f, radius, l.dip(22.0), l.dip(8.0), 0.30);
    rounded(c, f, radius, 0.94, |_, _| hex(0xfbfbfd));
    c.text(
        "Live visitors",
        (f.0 + l.dip(20.0)).round() as i32,
        (f.1 + l.dip(16.0)).round() as i32,
        l.dip(12.0),
        400,
        FONT,
        hex(0x6b6e80),
    );
    c.text(
        "1,284",
        (f.0 + l.dip(20.0)).round() as i32,
        (f.1 + l.dip(34.0)).round() as i32,
        l.dip(28.0),
        600,
        FONT_DISPLAY,
        hex(0x1b1c26),
    );
    // The line: a slow wave drifting left, the area under it tinted.
    let chart = RectF(
        f.0 + l.dip(150.0).min((f.2 - f.0) * 0.4),
        f.1 + l.dip(24.0),
        f.2 - l.dip(20.0),
        f.3 - l.dip(20.0),
    );
    let (cw, ch) = (chart.2 - chart.0, chart.3 - chart.1);
    let value = |x: f64| {
        let u = (x - chart.0) / cw;
        let p = t * 0.9;
        let v = 0.5
            + 0.22 * (u * 9.0 - p * 2.0).sin()
            + 0.12 * (u * 17.0 - p * 3.1 + 0.7).sin()
            + 0.18 * u;
        chart.3 - ch * v.clamp(0.05, 0.98)
    };
    let width = l.dip(2.0);
    c.shade(chart.grown(width), |x, y| {
        if x < chart.0 || x > chart.2 {
            return None;
        }
        let ly = value(x);
        // The distance across the line, from its slope.
        let slope = (value(x + 1.0) - value(x - 1.0)) / 2.0;
        let d = (y - ly).abs() / slope.hypot(1.0);
        let line = (width / 2.0 + 0.5 - d).clamp(0.0, 1.0);
        let under = if y > ly && y <= chart.3 {
            0.18 * (1.0 - (y - ly) / (chart.3 - ly).max(1.0))
        } else {
            0.0
        };
        let a = line.max(under);
        (a > 0.0).then(|| {
            let col = if line > under {
                hex(0x5b6fd6)
            } else {
                hex(0x8fa2ec)
            };
            (col, a)
        })
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(area: Rect, l: &DemoLayout, t: f64) -> Vec<u8> {
        let mut c = Canvas::new(area).unwrap();
        paint(&mut c, l, t);
        c.pixels().to_vec()
    }

    fn write_png(path: &std::path::Path, w: u32, h: u32, bgra: &[u8]) {
        let rgba: Vec<u8> = bgra
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| [p[2], p[1], p[0], p[3]])
            .collect();
        let file = std::fs::File::create(path).unwrap();
        let mut e = png::Encoder::new(std::io::BufWriter::new(file), w, h);
        e.set_color(png::ColorType::Rgba);
        e.set_depth(png::BitDepth::Eight);
        e.write_header().unwrap().write_image_data(&rgba).unwrap();
    }

    /// The backdrop at 1920 x 1080, 100 %, written to `target/demo-backdrop.png` to look
    /// at: opaque everywhere, its text drawn, its parts inside the monitor and apart.
    #[test]
    fn the_backdrop_paints_a_calm_desktop() {
        let m = Rect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let l = DemoLayout::new(m, 100);
        let px = picture(m, &l, 0.0);
        assert!(px.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
        let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
        let _ = std::fs::create_dir_all(&out);
        write_png(&out.join("demo-backdrop.png"), 1920, 1080, &px);
        // The paragraph's lines hold dark ink on the white window.
        let dark = |r: Rect| {
            let mut n = 0;
            for y in r.top..r.bottom {
                for x in r.left..r.right {
                    let i = ((y * 1920 + x) * 4) as usize;
                    if px[i..i + 3].iter().all(|&v| v < 110) {
                        n += 1;
                    }
                }
            }
            n
        };
        assert!(dark(l.paragraph) > 500, "{}", dark(l.paragraph));
        assert!(dark(l.headline) > 500, "{}", dark(l.headline));
        // The picker crosses distinct colours and ends on the sun, above the ridge.
        let pixel = |(x, y)| {
            let i = ((y * 1920 + x) * 4) as usize;
            &px[i..i + 3]
        };
        let [lake, hill, sky, sun] = l.picker_path().map(pixel);
        assert_ne!(lake, hill);
        assert_ne!(hill, sky);
        let (x, y) = l.picker_path()[1];
        assert_ne!(pixel((x, y - 5)), pixel((x, y + 5)));
        assert_eq!(sun, [0xc9, 0xf1, 0xff]);
        // The parts sit inside the monitor, above the taskbar, and do not overlap.
        for r in [l.notes, l.photo, l.widget] {
            assert!(r.left >= m.left && r.right <= m.right && r.top >= m.top);
            assert!(r.bottom <= l.taskbar.top, "{r:?}");
        }
        assert!(l.notes.right < l.photo.left && l.photo.bottom < l.widget.top);
        for r in [l.headline, l.chart, l.paragraph] {
            assert!(r.left > l.notes.left && r.right < l.notes.right);
            assert!(r.top > l.notes.top && r.bottom < l.notes.bottom, "{r:?}");
        }
    }

    /// The demo windows' caption glyphs are Windows 11's, at 100 and 150 %: minimise,
    /// maximise and close all drawn, and the maximise square's outer corners softer than the
    /// middle of its edges (rounded, not Windows 10's sharp square). Each window's caption is
    /// written to `target/demo-caption-<scale>.png` to look at.
    #[test]
    fn the_demo_windows_wear_windows_11_caption_glyphs() {
        for scale in [100_u32, 150] {
            let m = Rect {
                left: 0,
                top: 0,
                right: 1920 * scale as i32 / 100,
                bottom: 1080 * scale as i32 / 100,
            };
            let l = DemoLayout::new(m, scale);
            let px = picture(m, &l, 0.0);
            let w = m.right as usize;
            // How dark the pixel at x, y is, 0 to 255.
            let ink = |x: f64, y: f64| {
                let i = ((y.floor() as usize) * w + x.floor() as usize) * 4;
                255 - i32::from(px[i..i + 3].iter().copied().min().unwrap_or(255))
            };
            for r in [l.notes, l.photo] {
                let f = RectF::of(r);
                let (gy, g) = (f.1 + l.dip(20.0), l.dip(5.0));
                let xs = [f.2 - l.dip(126.0), f.2 - l.dip(80.0), f.2 - l.dip(34.0)];
                for x in xs {
                    let mut dark = 0;
                    for y in (gy - g) as i32..(gy + g) as i32 {
                        for xx in (x - g) as i32..(x + g) as i32 {
                            if ink(f64::from(xx) + 0.5, f64::from(y) + 0.5) > 80 {
                                dark += 1;
                            }
                        }
                    }
                    assert!(dark >= 6, "a glyph at {x} ({scale} %): {dark}");
                }
                // The square's top-left corner pixel against the middle of its top and left
                // edges, one pixel in from the box.
                let (left, top) = ((xs[1] - g).round(), (gy - g).round());
                let corner = ink(left + 0.5, top + 0.5);
                let edge = ink(xs[1], top + 0.5).min(ink(left + 0.5, gy));
                assert!(
                    corner < edge,
                    "rounded corner at {scale} %: corner {corner}, edges {edge}"
                );
                let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
                let _ = std::fs::create_dir_all(&out);
                let (x0, y0) = ((f.2 - l.dip(150.0)) as usize, r.top as usize);
                let (cw, ch) = (l.dip(150.0) as usize, l.dip(40.0) as usize);
                let crop: Vec<u8> = (y0..y0 + ch)
                    .flat_map(|y| px[(y * w + x0) * 4..(y * w + x0 + cw) * 4].to_vec())
                    .collect();
                if r == l.notes {
                    write_png(
                        &out.join(format!("demo-caption-{scale}.png")),
                        cw as u32,
                        ch as u32,
                        &crop,
                    );
                }
            }
        }
    }

    #[test]
    fn the_chart_steps_out_to_the_notes_and_back() {
        use snip_geometry::{Point, Zone, ZoneKind, ZoneLevel, ZoneScale, ZoneTree};

        for (right, bottom, scale) in [(1280, 720, 100), (3840, 2160, 150), (3840, 2160, 200)] {
            let monitor = Rect {
                left: 0,
                top: 0,
                right,
                bottom,
            };
            let l = DemoLayout::new(monitor, scale);
            let children = std::iter::once(l.notes)
                .chain(l.note_parts())
                .map(|rect| Zone {
                    rect,
                    kind: ZoneKind::Child,
                    depth: 1,
                    raw_depth: 1,
                    control: 0,
                });
            let scale = ZoneScale::new(scale);
            let tree = ZoneTree::at_scale(monitor, children, scale);
            let mut level = ZoneLevel::default();
            for part in [l.headline, l.chart] {
                let mut chain = tree.chain(Point {
                    x: (part.left + part.right) / 2,
                    y: (part.top + part.bottom) / 2,
                });
                assert_eq!(level.build(&mut chain, scale).unwrap().rect, part);
                assert_eq!(chain.len(), 3);
                assert_eq!(level.wheel(&chain, 1).unwrap().rect, l.notes);
                assert_eq!(level.wheel(&chain, -1).unwrap().rect, part);
            }
        }
    }

    #[test]
    fn the_card_moves_and_only_the_card_is_repainted() {
        let m = Rect {
            left: 0,
            top: 0,
            right: 2560,
            bottom: 1440,
        };
        let l = DemoLayout::new(m, 150);
        let card = |t: f64| {
            let mut c = Canvas::new(l.widget).unwrap();
            paint(&mut c, &l, t);
            c.pixels().to_vec()
        };
        assert_ne!(card(0.0), card(0.5));
        // Repainting the card alone gives what the whole backdrop shows there.
        let whole = picture(m, &l, 0.5);
        let alone = card(0.5);
        let w = (l.widget.right - l.widget.left) as usize;
        for y in 0..(l.widget.bottom - l.widget.top) as usize {
            let at = ((l.widget.top as usize + y) * 2560 + l.widget.left as usize) * 4;
            assert_eq!(
                &whole[at..at + w * 4],
                &alone[y * w * 4..(y + 1) * w * 4],
                "row {y}"
            );
        }
    }

    #[test]
    fn the_layout_scales_with_the_monitor() {
        let small = DemoLayout::new(
            Rect {
                left: 0,
                top: 0,
                right: 1280,
                bottom: 720,
            },
            100,
        );
        let big = DemoLayout::new(
            Rect {
                left: 0,
                top: 0,
                right: 3840,
                bottom: 2160,
            },
            200,
        );
        for l in [small, big] {
            assert!(l.photo.right <= l.monitor.right, "{l:?}");
            assert!(l.widget.bottom <= l.taskbar.top, "{l:?}");
        }
        assert_eq!(big.taskbar.bottom - big.taskbar.top, 96);
    }
}
