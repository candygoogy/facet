//! Painting into a target, in physical pixels.

use std::cell::RefCell;
use std::mem::ManuallyDrop;
use std::rc::Rc;

use snip_geometry::{PointF, Rect, RectF};
use snip_win::WinError;
use windows::Win32::Foundation::D2DERR_WRONG_RESOURCE_DOMAIN;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED,
    D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN,
    D2D1_FILL_MODE_ALTERNATE, D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_ALIASED, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_BRUSH_PROPERTIES1,
    D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_PROPERTIES1, D2D1_BRUSH_PROPERTIES, D2D1_CAP_STYLE_FLAT,
    D2D1_DASH_STYLE_CUSTOM, D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP,
    D2D1_EXTEND_MODE_WRAP, D2D1_GAMMA_2_2, D2D1_INTERPOLATION_MODE,
    D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, D2D1_INTERPOLATION_MODE_LINEAR,
    D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, D2D1_LAYER_OPTIONS1_NONE, D2D1_LAYER_PARAMETERS1,
    D2D1_LINE_JOIN_MITER_OR_BEVEL, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
    D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES, D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES1,
    D2D1_STROKE_TRANSFORM_TYPE_NORMAL, ID2D1BitmapBrush1, ID2D1Brush, ID2D1DeviceContext,
    ID2D1Factory1, ID2D1Geometry, ID2D1GeometrySink, ID2D1Layer, ID2D1LinearGradientBrush,
    ID2D1PathGeometry, ID2D1RadialGradientBrush, ID2D1RenderTarget, ID2D1StrokeStyle,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FONT_FEATURE, DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES, DWRITE_FONT_STRETCH_NORMAL,
    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT, DWRITE_LINE_SPACING_METHOD_UNIFORM,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING,
    DWRITE_TEXT_RANGE, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER,
    DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP, IDWriteFactory, IDWriteFontCollection,
    IDWriteTextFormat, IDWriteTextLayout, IDWriteTypography,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::core::{BOOL, HSTRING, w};

use crate::renderer::{Image, Target, is_loss, win};

/// The Windows 11 system font.
pub const UI_FONT: &str = "Segoe UI Variable Text";
/// The Windows 11 icon font.
pub const ICON_FONT: &str = "Segoe Fluent Icons";
/// Used for [`ICON_FONT`] where it is not installed. It has the same code points.
const ICON_FONT_FALLBACK: &str = "Segoe MDL2 Assets";

/// `windows` 0.62 takes points as `windows_numerics::Vector2`, a crate it does not
/// re-export, so the type cannot be named here. This builds one through the `point` field
/// of `D2D1_ELLIPSE`.
macro_rules! vec2 {
    ($x:expr, $y:expr) => {{
        let mut e = D2D1_ELLIPSE::default();
        e.point.X = $x;
        e.point.Y = $y;
        e.point
    }};
}

/// Horizontal placement of text in its rectangle. Text is always centred vertically.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextAlign {
    /// Left edge.
    Start,
    /// Centre.
    Center,
    /// Right edge.
    End,
}

/// How text looks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextStyle {
    /// Font family, such as [`UI_FONT`] or [`ICON_FONT`].
    pub family: &'static str,
    /// Size in physical pixels.
    pub size: f32,
    /// Weight, 100 to 900: 400 is regular, 600 semibold.
    pub weight: u16,
    /// Horizontal placement.
    pub align: TextAlign,
}

/// How [`Painter::text_lines`] fits text: at most `lines` lines of `line_height` pixels
/// (as `f32` bits, so the key can be compared exactly).
type Fit = (u8, u32);

/// A dash pattern, in units of the stroke's width (so it grows with the width): `dash`
/// drawn, then `gap` left out, again and again. The pattern starts `offset` into itself;
/// dashes have square-cut ends.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Dashes {
    /// Length of a dash.
    pub dash: f32,
    /// Length of a gap.
    pub gap: f32,
    /// How far into the pattern the line starts.
    pub offset: f32,
}

impl Dashes {
    fn key(self) -> [u32; 3] {
        [self.dash, self.gap, self.offset].map(f32::to_bits)
    }
}

/// How many text layouts a [`FormatCache`] keeps: every label of the bars and the cards,
/// with room for the size label's last values.
const LAYOUTS: usize = 64;
/// How many layouts of texts that change from frame to frame ([`Painter::text_passing`]) a
/// [`FormatCache`] keeps, apart from the others. Trimming measures and draws seven
/// changing strings (two per handle, two for the kept part and one playhead).
/// Leave room for "Keeps", progress and the old clock during a bar cross-fade.
const PASSING: usize = 20;
/// How many geometries a [`FormatCache`] keeps ([`Painter::geometry`]).
const GEOMETRIES: usize = 16;
/// The mitre limit of [`Painter::polyline_dashed`]'s joins, in half widths of the line.
pub(crate) const DASHED_MITER_LIMIT: f32 = 10.0;
/// How many dashed stroke styles a [`SharedFormats`] keeps: a freeform outline painted by
/// parts asks for a new dash offset at most frames.
const DASH_STYLES: usize = 16;
/// How many two-stop vertical gradient brushes a target keeps for [`Painter::fill_round_rect_vertical`].
const VGRADS: usize = 8;
/// How many multi-stop linear gradient brushes a target keeps for [`Painter::fill_rect_gradient`].
const LINEAR_GRADS: usize = 16;
/// How many radial vignette brushes a target keeps for [`Painter::fill_vignette_rect`] and its kin.
const VIGNETTES: usize = 4;
/// Normalized radial distances where the 9-stop vignette brush samples [`crate::backdrop::vignette_t`].
const VIGNETTE_STOP_DISTANCES: [f32; 9] = [0.0, 0.15, 0.30, 0.45, 0.58, 0.70, 0.82, 0.92, 1.0];
/// Marks the geometries of [`Painter::clip_round_rect`] among those a renderer keeps.
const CLIP_RR_GEOMETRY: u32 = 0x636c_7272;

/// What a text layout was made for: its text, style, fit and box.
#[derive(Debug, Clone, PartialEq)]
struct LayoutKey {
    text: String,
    style: TextStyle,
    /// The fit of [`Painter::text_lines`]; `None` for one line, not trimmed.
    fit: Option<Fit>,
    /// The box's width and height (as `f32` bits).
    max: [u32; 2],
    /// Digits in tabular figures ([`Painter::text_tabular`]).
    tabular: bool,
}

/// A geometry kept by [`Painter::geometry`]: what made it, as numbers (`f32` bits).
pub(crate) type GeometryKey = [u32; 8];

/// The side of the conic gradient's bitmap, in pixels: scaled up to the glow's rectangle,
/// its colours change slowly enough round the rectangle's edge to look smooth.
pub(crate) const CONIC_SIDE: u32 = 256;

/// What a two-stop vertical gradient brush is made for: top and bottom colours.
type VGradKey = ([u8; 4], [u8; 4]);

/// What a multi-stop linear gradient brush is made for: per stop `(position bits, [b, g, r],
/// normalized alpha bits)`.
type LinearGradKey = Vec<(u32, [u8; 3], u32)>;

/// What a dash tile is made for: dash and gap in pixels, and colour.
type DashKey = ([u32; 2], [u8; 4]);

/// The two tiles of a dash pattern, one pattern long, as bitmap brushes that repeat them:
/// across (for the top and bottom edges) and down (for the left and right ones).
#[derive(Clone)]
struct DashBrushes {
    across: ID2D1BitmapBrush1,
    down: ID2D1BitmapBrush1,
}

thread_local! {
    /// The formats and layouts [`measure_width`] measures with, on this thread.
    static MEASURING: RefCell<Option<SharedFormats>> =
        const { RefCell::new(None) };
}

/// The width in pixels of `s` on one line in `style`, as [`Painter::text_width`] measures
/// it, but with no target: for a layout that must size itself before it is painted (a
/// tooltip). Each text is laid out once per thread and kept while it is used. `None` when
/// DirectWrite cannot measure it.
pub(crate) fn measure_width(s: &str, style: &TextStyle) -> Option<f32> {
    with_measuring(|cache| {
        let (width, _) = cache.text_metrics(s, style, (f32::MAX, f32::MAX), true, false)?;
        Ok(width)
    })
}

/// As [`Painter::text_advance`], including trailing spaces, without keeping the user's
/// text or its layout in either of the UI caches.
pub(crate) fn annotation_advance(s: &str, style: &TextStyle) -> Option<f32> {
    with_measuring(|cache| {
        let layout = cache.annotation_layout(s, style, f32::MAX)?;
        let (_, advance) = SharedFormats::metrics(&layout)?;
        Ok(advance)
    })
}

fn with_measuring<T>(f: impl FnOnce(&mut SharedFormats) -> Result<T, WinError>) -> Option<T> {
    MEASURING.with_borrow_mut(|cache| {
        if cache.is_none() {
            // SAFETY: factory creation with no options; nothing is borrowed.
            let dwrite: IDWriteFactory = unsafe {
                windows::Win32::Graphics::DirectWrite::DWriteCreateFactory(
                    windows::Win32::Graphics::DirectWrite::DWRITE_FACTORY_TYPE_SHARED,
                )
            }
            .ok()?;
            *cache = Some(SharedFormats::new(dwrite));
        }
        f(cache.as_mut()?).ok()
    })
}

/// One cached DirectWrite text layout and its lazily measured `(width, advance)`.
struct CachedLayout {
    key: LayoutKey,
    layout: IDWriteTextLayout,
    /// `(metrics.width, metrics.widthIncludingTrailingWhitespace)` once measured.
    metrics: Option<(f32, f32)>,
    used: u64,
}

/// One run passed to [`Painter::text_runs`].
pub(crate) struct TextRun<'a> {
    pub(crate) text: &'a str,
    pub(crate) style: TextStyle,
    pub(crate) bgra: [u8; 4],
    pub(crate) tabular: bool,
}

/// A vertical hairline drawn in a `room`-wide gap before one non-empty run in
/// [`Painter::text_runs`].
#[derive(Clone, Copy)]
pub(crate) struct RunDivider {
    pub(crate) before: usize,
    pub(crate) room: f32,
    pub(crate) gap: f32,
    pub(crate) width: f32,
    pub(crate) height: f32,
    pub(crate) bgra: [u8; 4],
}

/// Key for the cached DirectWrite text format of captions (no user text stored).
#[derive(Debug, Clone, Copy, PartialEq)]
struct CaptionFormatKey {
    family: &'static str,
    size: u16,
    /// The largest letters' size ([`snip_draw::TextBox::em`]), which spaces the lines.
    em: f32,
    bold: bool,
    alignment: snip_draw::Alignment,
}

/// Device-independent DirectWrite formats/layouts and Direct2D stroke styles/geometries
/// shared across all targets of one [`crate::Renderer`], so `warm_up` populates frame 1 of
/// real overlay windows and multi-monitor windows share layouts.
pub(crate) struct SharedFormats {
    dwrite: IDWriteFactory,
    /// Cached check for [`ICON_FONT`] availability, avoiding repeated `GetSystemFontCollection`.
    icon_font_installed: Option<bool>,
    formats: Vec<(TextStyle, IDWriteTextFormat)>,
    /// Only the last annotation style. Picture font sizes may vary independently of DPI.
    annotation: Option<(TextStyle, IDWriteTextFormat)>,
    /// Last caption format (paragraph near, emergency-break wrap, alignment, uniform line spacing).
    caption: Option<(CaptionFormatKey, IDWriteTextFormat)>,
    /// Formats for [`Painter::text_lines`], which wrap and trim with an ellipsis.
    fitted: Vec<((TextStyle, Fit), IDWriteTextFormat)>,
    /// Stroke styles for [`Painter::polyline_dashed`].
    dashed: Vec<([u32; 3], ID2D1StrokeStyle)>,
    /// Text laid out for [`Painter::text`] and its kin, zero-shift LRU via `tick`.
    layouts: Vec<CachedLayout>,
    /// Text laid out for [`Painter::text_passing`], zero-shift LRU via `tick`: kept
    /// apart, so a value passing by each frame never pushes out a bar's label.
    passing: Vec<CachedLayout>,
    /// Geometries of [`Painter::geometry`], zero-shift LRU via `tick`.
    geometries: Vec<(GeometryKey, ID2D1Geometry, u64)>,
    /// Cached OpenType `tnum` typography shared across every `tabular` layout.
    tabular_typography: Option<IDWriteTypography>,
    /// Monotonic access counter for zero-shift LRU eviction.
    tick: u64,
}

impl SharedFormats {
    pub(crate) fn new(dwrite: IDWriteFactory) -> SharedFormats {
        SharedFormats {
            dwrite,
            icon_font_installed: None,
            formats: Vec::new(),
            annotation: None,
            caption: None,
            fitted: Vec::new(),
            dashed: Vec::new(),
            layouts: Vec::new(),
            passing: Vec::new(),
            geometries: Vec::new(),
            tabular_typography: None,
            tick: 0,
        }
    }

    /// Drops transient passing-text layouts (`Painter::text_passing`) while idle; steady
    /// bar/control labels in `layouts` stay warm.
    pub(crate) fn trim_passing(&mut self) {
        self.passing.clear();
    }

    #[cfg(test)]
    pub(crate) fn counts(&self) -> (usize, usize) {
        (self.layouts.len(), self.passing.len())
    }

    #[cfg(test)]
    pub(crate) fn passing_layouts(&self) -> Vec<IDWriteTextLayout> {
        self.passing.iter().map(|e| e.layout.clone()).collect()
    }

    /// The layout of `s` in `style` in a box of `max_w` by `max_h` pixels: on one line
    /// (`fit` `None`, as [`Painter::text`]) or fitted (as [`Painter::text_lines`]). Made
    /// once and kept while it is used: among the [`PASSING`] texts that change from frame
    /// to frame when `passing`, else among the [`LAYOUTS`] others.
    pub(crate) fn layout(
        &mut self,
        s: &str,
        style: &TextStyle,
        fit: Option<Fit>,
        max: (f32, f32),
        passing: bool,
    ) -> Result<IDWriteTextLayout, WinError> {
        self.layout_in(s, style, fit, max, passing, false)
    }

    /// [`SharedFormats::layout`], its digits in tabular figures (OpenType `tnum`, all as
    /// wide as "0") when `tabular`.
    pub(crate) fn layout_in(
        &mut self,
        s: &str,
        style: &TextStyle,
        fit: Option<Fit>,
        max: (f32, f32),
        passing: bool,
        tabular: bool,
    ) -> Result<IDWriteTextLayout, WinError> {
        let idx = self.layout_index(s, style, fit, max, passing, tabular)?;
        let list = if passing {
            &self.passing
        } else {
            &self.layouts
        };
        Ok(list[idx].layout.clone())
    }

    /// The cached `(width, widthIncludingTrailingWhitespace)` of `s` in `style` with box
    /// `max`, measured once on demand.
    pub(crate) fn text_metrics(
        &mut self,
        s: &str,
        style: &TextStyle,
        max: (f32, f32),
        passing: bool,
        tabular: bool,
    ) -> Result<(f32, f32), WinError> {
        let idx = self.layout_index(s, style, None, max, passing, tabular)?;
        let list = if passing {
            &mut self.passing
        } else {
            &mut self.layouts
        };
        Self::entry_metrics(&mut list[idx])
    }

    /// The cached `(layout, widthIncludingTrailingWhitespace)` of `s` in `style` with box
    /// `max`, measured once on demand.
    fn layout_with_advance(
        &mut self,
        s: &str,
        style: &TextStyle,
        max: (f32, f32),
        passing: bool,
        tabular: bool,
    ) -> Result<(IDWriteTextLayout, f32), WinError> {
        let idx = self.layout_index(s, style, None, max, passing, tabular)?;
        let list = if passing {
            &mut self.passing
        } else {
            &mut self.layouts
        };
        let entry = &mut list[idx];
        let (_, advance) = Self::entry_metrics(entry)?;
        Ok((entry.layout.clone(), advance))
    }

    fn entry_metrics(entry: &mut CachedLayout) -> Result<(f32, f32), WinError> {
        if let Some(m) = entry.metrics {
            return Ok(m);
        }
        let pair = Self::metrics(&entry.layout)?;
        entry.metrics = Some(pair);
        Ok(pair)
    }

    fn metrics(layout: &IDWriteTextLayout) -> Result<(f32, f32), WinError> {
        let mut metrics = windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_METRICS::default();
        // SAFETY: `metrics` is a live local the call fills in.
        unsafe { layout.GetMetrics(&mut metrics) }.map_err(win("render: text metrics"))?;
        Ok((metrics.width, metrics.widthIncludingTrailingWhitespace))
    }

    fn annotation_layout(
        &mut self,
        s: &str,
        style: &TextStyle,
        height: f32,
    ) -> Result<IDWriteTextLayout, WinError> {
        let format = match &self.annotation {
            Some((last, format)) if last == style => format.clone(),
            _ => {
                let format = self.create(style)?;
                self.annotation = Some((*style, format.clone()));
                format
            }
        };
        self.make_layout(s, &format, f32::MAX, height, false)
    }

    fn caption_layout(
        &mut self,
        t: &snip_draw::TextBox,
        width: f32,
    ) -> Result<(IDWriteTextLayout, u32), WinError> {
        let key = CaptionFormatKey {
            family: t.style.family,
            size: t.style.size,
            em: t.em(),
            bold: t.style.bold,
            alignment: t.alignment,
        };
        let format = match &self.caption {
            Some((last, format)) if *last == key => format.clone(),
            _ => {
                let align = match t.alignment {
                    snip_draw::Alignment::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
                    snip_draw::Alignment::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                    snip_draw::Alignment::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
                };
                let family = HSTRING::from(t.style.family);
                let em = key.em;
                // SAFETY: `family` lives through the call; all other arguments are plain values.
                let format = unsafe {
                    let f = self
                        .dwrite
                        .CreateTextFormat(
                            &family,
                            None,
                            DWRITE_FONT_WEIGHT(if t.style.bold { 700 } else { 400 }),
                            DWRITE_FONT_STYLE_NORMAL,
                            DWRITE_FONT_STRETCH_NORMAL,
                            f32::from(key.size),
                            w!("en-us"),
                        )
                        .map_err(win("render: CreateTextFormat"))?;
                    f.SetTextAlignment(align)
                        .and_then(|()| f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR))
                        .and_then(|()| {
                            f.SetWordWrapping(
                                windows::Win32::Graphics::DirectWrite::DWRITE_WORD_WRAPPING_EMERGENCY_BREAK,
                            )
                        })
                        .and_then(|()| {
                            f.SetLineSpacing(
                                DWRITE_LINE_SPACING_METHOD_UNIFORM,
                                em * 1.4,
                                em * 1.05,
                            )
                        })
                        .map_err(win("caption format"))?;
                    f
                };
                self.caption = Some((key, format.clone()));
                format
            }
        };
        self.make_layout_counted(&t.text, &format, width.max(1.), f32::MAX, false)
    }

    fn make_layout(
        &mut self,
        s: &str,
        format: &IDWriteTextFormat,
        max_w: f32,
        max_h: f32,
        tabular: bool,
    ) -> Result<IDWriteTextLayout, WinError> {
        self.make_layout_counted(s, format, max_w, max_h, tabular)
            .map(|(layout, _)| layout)
    }

    fn make_layout_counted(
        &mut self,
        s: &str,
        format: &IDWriteTextFormat,
        max_w: f32,
        max_h: f32,
        tabular: bool,
    ) -> Result<(IDWriteTextLayout, u32), WinError> {
        let mut stack_wide = [0u16; 128];
        let heap_wide: Vec<u16>;
        let wide: &[u16] = if s.len() <= stack_wide.len() {
            let mut n = 0;
            for u in s.encode_utf16() {
                stack_wide[n] = u;
                n += 1;
            }
            &stack_wide[..n]
        } else {
            heap_wide = s.encode_utf16().collect();
            &heap_wide
        };
        let wide_len = wide.len() as u32;
        // SAFETY: `wide` and `format` outlive the call that reads them.
        let layout = unsafe { self.dwrite.CreateTextLayout(wide, format, max_w, max_h) }
            .map_err(win("render: CreateTextLayout"))?;
        if tabular {
            let typography = match &self.tabular_typography {
                Some(t) => t.clone(),
                None => {
                    let feature = DWRITE_FONT_FEATURE {
                        nameTag: DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES,
                        parameter: 1,
                    };
                    // SAFETY: `dwrite` is a live factory; the feature is a plain value.
                    let t = unsafe {
                        self.dwrite.CreateTypography().and_then(|t| {
                            t.AddFontFeature(feature)?;
                            Ok(t)
                        })
                    }
                    .map_err(win("render: tabular figures"))?;
                    self.tabular_typography = Some(t.clone());
                    t
                }
            };
            let range = DWRITE_TEXT_RANGE {
                startPosition: 0,
                length: wide_len,
            };
            // SAFETY: `typography` lives until `SetTypography` retains its own reference.
            unsafe { layout.SetTypography(&typography, range) }
                .map_err(win("render: tabular figures"))?;
        }
        Ok((layout, wide_len))
    }

    fn layout_index(
        &mut self,
        s: &str,
        style: &TextStyle,
        fit: Option<Fit>,
        (max_w, max_h): (f32, f32),
        passing: bool,
        tabular: bool,
    ) -> Result<usize, WinError> {
        let max = [max_w.to_bits(), max_h.to_bits()];
        self.tick = self.tick.wrapping_add(1);
        let now_tick = self.tick;
        let (list, keep) = if passing {
            (&mut self.passing, PASSING)
        } else {
            (&mut self.layouts, LAYOUTS)
        };
        let found = list.iter().position(|e| {
            e.key.text == s
                && e.key.style == *style
                && e.key.fit == fit
                && e.key.max == max
                && e.key.tabular == tabular
        });
        if let Some(i) = found {
            list[i].used = now_tick;
            return Ok(i);
        }
        let format = match fit {
            None => self.get(style)?,
            Some((lines, height)) => self.get_fitted(style, lines, f32::from_bits(height))?,
        };
        let layout = self.make_layout(s, &format, max_w, max_h, tabular)?;
        let list = if passing {
            &mut self.passing
        } else {
            &mut self.layouts
        };
        if list.len() >= keep {
            let evict = list
                .iter()
                .enumerate()
                .min_by_key(|(_, e)| e.used)
                .map_or(0, |(i, _)| i);
            let slot = &mut list[evict];
            slot.key.text.clear();
            slot.key.text.push_str(s);
            slot.key.style = *style;
            slot.key.fit = fit;
            slot.key.max = max;
            slot.key.tabular = tabular;
            slot.layout = layout;
            slot.metrics = None;
            slot.used = now_tick;
            Ok(evict)
        } else {
            list.push(CachedLayout {
                key: LayoutKey {
                    text: s.to_owned(),
                    style: *style,
                    fit,
                    max,
                    tabular,
                },
                layout,
                metrics: None,
                used: now_tick,
            });
            Ok(list.len() - 1)
        }
    }

    /// The geometry of `key`, made by `make` when it is not kept.
    fn geometry(
        &mut self,
        factory: &ID2D1Factory1,
        key: GeometryKey,
        make: impl FnOnce(&ID2D1Factory1) -> windows::core::Result<ID2D1Geometry>,
    ) -> Result<ID2D1Geometry, WinError> {
        self.tick = self.tick.wrapping_add(1);
        let now_tick = self.tick;
        if let Some(i) = self.geometries.iter().position(|(k, _, _)| *k == key) {
            self.geometries[i].2 = now_tick;
            return Ok(self.geometries[i].1.clone());
        }
        let made = make(factory).map_err(win("render: geometry"))?;
        let entry = (key, made.clone(), now_tick);
        if self.geometries.len() >= GEOMETRIES {
            let evict = self
                .geometries
                .iter()
                .enumerate()
                .min_by_key(|(_, (_, _, used))| *used)
                .map_or(0, |(i, _)| i);
            self.geometries[evict] = entry;
        } else {
            self.geometries.push(entry);
        }
        Ok(made)
    }

    /// The stroke style of `dashes`: square-cut ends, mitred joins (bevelled where sharp).
    fn dashed(
        &mut self,
        factory: &ID2D1Factory1,
        dashes: Dashes,
    ) -> Result<ID2D1StrokeStyle, WinError> {
        let key = dashes.key();
        if let Some((_, s)) = self.dashed.iter().find(|(k, _)| *k == key) {
            return Ok(s.clone());
        }
        let props = D2D1_STROKE_STYLE_PROPERTIES1 {
            startCap: D2D1_CAP_STYLE_FLAT,
            endCap: D2D1_CAP_STYLE_FLAT,
            dashCap: D2D1_CAP_STYLE_FLAT,
            lineJoin: D2D1_LINE_JOIN_MITER_OR_BEVEL,
            miterLimit: DASHED_MITER_LIMIT,
            dashStyle: D2D1_DASH_STYLE_CUSTOM,
            dashOffset: dashes.offset,
            transformType: D2D1_STROKE_TRANSFORM_TYPE_NORMAL,
        };
        let pattern = [dashes.dash, dashes.gap];
        // SAFETY: `props` and `pattern` outlive the call that reads them.
        let style: ID2D1StrokeStyle = unsafe {
            factory
                .CreateStrokeStyle(&props, Some(&pattern))
                .map_err(win("render: CreateStrokeStyle (dashed)"))?
                .into()
        };
        if self.dashed.len() >= DASH_STYLES {
            self.dashed.remove(0);
        }
        self.dashed.push((key, style.clone()));
        Ok(style)
    }

    /// The format of `style` for at most `lines` lines of `line_height` pixels, top
    /// aligned (one line: centred vertically, as [`Painter::text`]), cut with "…".
    fn get_fitted(
        &mut self,
        style: &TextStyle,
        lines: u8,
        line_height: f32,
    ) -> Result<IDWriteTextFormat, WinError> {
        let key = (*style, (lines, line_height.to_bits()));
        if let Some((_, f)) = self.fitted.iter().find(|(k, _)| *k == key) {
            return Ok(f.clone());
        }
        let format = self.create(style)?;
        let trimming = DWRITE_TRIMMING {
            granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
            delimiter: 0,
            delimiterCount: 0,
        };
        // SAFETY: a live format; `trimming` outlives the call that reads it.
        unsafe {
            let sign = self
                .dwrite
                .CreateEllipsisTrimmingSign(&format)
                .map_err(win("render: CreateEllipsisTrimmingSign"))?;
            format
                .SetTrimming(&trimming, &sign)
                .map_err(win("render: SetTrimming"))?;
            if lines > 1 {
                // Uniform lines, so `lines` of them fill the rectangle exactly and the
                // next one is trimmed away. The baseline sits at 80 % of a line, as
                // Segoe UI's ascent does at its default spacing.
                format
                    .SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)
                    .and_then(|()| format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR))
                    .and_then(|()| {
                        format.SetLineSpacing(
                            DWRITE_LINE_SPACING_METHOD_UNIFORM,
                            line_height,
                            line_height * 0.8,
                        )
                    })
                    .map_err(win("render: text wrapping setup"))?;
            }
        }
        self.fitted.push((key, format.clone()));
        Ok(format)
    }

    fn get(&mut self, style: &TextStyle) -> Result<IDWriteTextFormat, WinError> {
        if let Some((_, f)) = self.formats.iter().find(|(s, _)| s == style) {
            return Ok(f.clone());
        }
        let format = self.create(style)?;
        self.formats.push((*style, format.clone()));
        Ok(format)
    }

    /// A new one-line format of `style`, centred vertically, not wrapped or trimmed.
    fn create(&mut self, style: &TextStyle) -> Result<IDWriteTextFormat, WinError> {
        let align: DWRITE_TEXT_ALIGNMENT = match style.align {
            TextAlign::Start => DWRITE_TEXT_ALIGNMENT_LEADING,
            TextAlign::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
            TextAlign::End => DWRITE_TEXT_ALIGNMENT_TRAILING,
        };
        let family = if style.family == ICON_FONT && !self.icon_font_installed() {
            HSTRING::from(ICON_FONT_FALLBACK)
        } else {
            HSTRING::from(style.family)
        };
        // SAFETY: `family` lives through the call; the rest are plain values.
        let format = unsafe {
            let f = self
                .dwrite
                .CreateTextFormat(
                    &family,
                    None,
                    DWRITE_FONT_WEIGHT(i32::from(style.weight)),
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    style.size,
                    w!("en-us"),
                )
                .map_err(win("render: CreateTextFormat"))?;
            f.SetTextAlignment(align)
                .and_then(|()| f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER))
                .and_then(|()| f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP))
                .map_err(win("render: text format setup"))?;
            f
        };
        Ok(format)
    }

    fn icon_font_installed(&mut self) -> bool {
        if let Some(installed) = self.icon_font_installed {
            return installed;
        }
        let installed = self.installed(ICON_FONT);
        self.icon_font_installed = Some(installed);
        installed
    }

    /// Whether the font family `name` is installed.
    fn installed(&self, name: &str) -> bool {
        let name = HSTRING::from(name);
        let mut collection: Option<IDWriteFontCollection> = None;
        let (mut index, mut exists) = (0u32, BOOL(0));
        // SAFETY: every pointer refers to a live local; `name` outlives the calls.
        let found = unsafe {
            self.dwrite
                .GetSystemFontCollection(&mut collection, false)
                .and_then(|()| match &collection {
                    Some(c) => c.FindFamilyName(&name, &mut index, &mut exists),
                    None => Ok(()),
                })
        };
        found.is_ok() && exists.as_bool()
    }
}

/// Cached linear + radial gradient brush pair for [`Painter::glow_around_rect`].
#[derive(Clone)]
pub(crate) struct GlowBrushes {
    pub(crate) linear: ID2D1LinearGradientBrush,
    pub(crate) radial: ID2D1RadialGradientBrush,
}

type GlowKey = ([u8; 3], Vec<(u32, u32)>);

const GLOW_BRUSHES: usize = 8;

/// Device-independent cache (shared across the renderer) plus device-dependent brushes
/// made so far by one target, so each is made once.
pub(crate) struct FormatCache {
    shared: Rc<RefCell<SharedFormats>>,
    /// Dash tiles for [`Painter::stroke_rect_dashed`]: dash and gap in pixels, colour.
    dash_tiles: Vec<(DashKey, DashBrushes)>,
    /// The Text extractor's conic gradient as a bitmap brush ([`FormatCache::conic`]).
    conic: Option<ID2D1BitmapBrush1>,
    /// Cached two-stop linear gradient brushes for [`Painter::fill_round_rect_vertical`].
    vgrads: Vec<(VGradKey, ID2D1LinearGradientBrush, u64)>,
    /// Cached multi-stop linear gradient brushes for [`Painter::fill_rect_gradient`].
    linear_grads: Vec<(LinearGradKey, ID2D1LinearGradientBrush, u64)>,
    /// Cached linear/radial gradient brushes for [`Painter::glow_around_rect`].
    glow_brushes: Vec<(GlowKey, GlowBrushes, u64)>,
    /// Cached scale-normalized 9-stop radial vignette brushes keyed by quantized
    /// `(center / scale, edge / scale)` in `0..=65535`, storing `(key, base_scale, brush, tick)`.
    vignettes: Vec<([u32; 2], f32, ID2D1RadialGradientBrush, u64)>,
    /// Monotonic access counter for zero-shift LRU eviction.
    tick: u64,
}

impl FormatCache {
    pub(crate) fn new(shared: Rc<RefCell<SharedFormats>>) -> FormatCache {
        FormatCache {
            shared,
            dash_tiles: Vec::new(),
            conic: None,
            vgrads: Vec::new(),
            linear_grads: Vec::new(),
            glow_brushes: Vec::new(),
            vignettes: Vec::new(),
            tick: 0,
        }
    }

    /// The Text extractor's conic gradient ([`crate::controls::conic_pixels`]) as a brush:
    /// a [`CONIC_SIDE`]-pixel square, clamped at its edges and sampled smoothly. Made once,
    /// the first time the glow shows on this target.
    pub(crate) fn conic(
        &mut self,
        ctx: &ID2D1DeviceContext,
    ) -> Result<ID2D1BitmapBrush1, WinError> {
        if let Some(b) = &self.conic {
            return Ok(b.clone());
        }
        let pixels = crate::controls::conic_pixels(CONIC_SIDE);
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
            ..Default::default()
        };
        let brush = D2D1_BITMAP_BRUSH_PROPERTIES1 {
            extendModeX: D2D1_EXTEND_MODE_CLAMP,
            extendModeY: D2D1_EXTEND_MODE_CLAMP,
            interpolationMode: D2D1_INTERPOLATION_MODE_LINEAR,
        };
        // SAFETY: `pixels` holds `CONIC_SIDE` rows of `CONIC_SIDE` pixels, as the pitch says;
        // the properties outlive the calls.
        let made = unsafe {
            ctx.CreateBitmap(
                D2D_SIZE_U {
                    width: CONIC_SIDE,
                    height: CONIC_SIDE,
                },
                Some(pixels.as_ptr().cast()),
                CONIC_SIDE * 4,
                &props,
            )
            .and_then(|bitmap| ctx.CreateBitmapBrush(&bitmap, Some(&brush), None))
        }
        .map_err(win("render: conic brush"))?;
        self.conic = Some(made.clone());
        Ok(made)
    }

    fn layout(
        &mut self,
        s: &str,
        style: &TextStyle,
        fit: Option<Fit>,
        max: (f32, f32),
        passing: bool,
        tabular: bool,
    ) -> Result<IDWriteTextLayout, WinError> {
        self.shared
            .borrow_mut()
            .layout_in(s, style, fit, max, passing, tabular)
    }

    /// Cached two-stop linear gradient brush for `(top, bottom)`.
    fn vgrad(
        &mut self,
        ctx: &ID2D1DeviceContext,
        top: [u8; 4],
        bottom: [u8; 4],
    ) -> windows::core::Result<ID2D1LinearGradientBrush> {
        let key = (top, bottom);
        self.tick = self.tick.wrapping_add(1);
        let now_tick = self.tick;
        if let Some(i) = self.vgrads.iter().position(|(k, _, _)| *k == key) {
            self.vgrads[i].2 = now_tick;
            return Ok(self.vgrads[i].1.clone());
        }
        let rt: &ID2D1RenderTarget = ctx;
        let stops = [
            D2D1_GRADIENT_STOP {
                position: 0.0,
                color: color(top),
            },
            D2D1_GRADIENT_STOP {
                position: 1.0,
                color: color(bottom),
            },
        ];
        // SAFETY: live device context; `stops` outlive `CreateGradientStopCollection`.
        let brush = unsafe {
            let collection =
                rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
            rt.CreateLinearGradientBrush(
                &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                    startPoint: vec2!(0.0, 0.0),
                    endPoint: vec2!(0.0, 1.0),
                },
                None,
                &collection,
            )?
        };
        let entry = (key, brush.clone(), now_tick);
        if self.vgrads.len() >= VGRADS {
            let evict = self
                .vgrads
                .iter()
                .enumerate()
                .min_by_key(|(_, (_, _, used))| *used)
                .map_or(0, |(i, _)| i);
            self.vgrads[evict] = entry;
        } else {
            self.vgrads.push(entry);
        }
        Ok(brush)
    }

    /// Cached linear + radial gradient brush pair for [`Painter::glow_around_rect`], keyed
    /// by exact `(rgb, stops)` bit patterns so 240 Hz pulse animations allocate zero COM
    /// objects per frame.
    pub(crate) fn glow_brushes(
        &mut self,
        ctx: &ID2D1DeviceContext,
        rgb: [u8; 3],
        stops: &[(f32, f32)],
    ) -> windows::core::Result<GlowBrushes> {
        self.tick = self.tick.wrapping_add(1);
        let now_tick = self.tick;
        let matches = |k: &GlowKey| {
            k.0 == rgb
                && k.1.len() == stops.len()
                && k.1
                    .iter()
                    .zip(stops)
                    .all(|(&(pb, ab), &(p, a))| pb == p.to_bits() && ab == a.to_bits())
        };
        if let Some(i) = self.glow_brushes.iter().position(|(k, _, _)| matches(k)) {
            self.glow_brushes[i].2 = now_tick;
            return Ok(self.glow_brushes[i].1.clone());
        }
        let rt: &ID2D1RenderTarget = ctx;
        let [r_c, g_c, b_c] = rgb.map(|c| f32::from(c) / 255.0);
        let to_stop = |&(position, alpha): &(f32, f32)| D2D1_GRADIENT_STOP {
            position: position.clamp(0.0, 1.0),
            color: D2D1_COLOR_F {
                r: r_c,
                g: g_c,
                b: b_c,
                a: alpha.clamp(0.0, 1.0),
            },
        };
        let mut stack_stops = [D2D1_GRADIENT_STOP::default(); 20];
        let heap_stops: Vec<D2D1_GRADIENT_STOP>;
        let d2d_stops: &[D2D1_GRADIENT_STOP] = if stops.len() <= stack_stops.len() {
            for (dst, s) in stack_stops.iter_mut().zip(stops) {
                *dst = to_stop(s);
            }
            &stack_stops[..stops.len()]
        } else {
            heap_stops = stops.iter().map(to_stop).collect();
            &heap_stops
        };
        // SAFETY: live device context; `d2d_stops` outlive `CreateGradientStopCollection`.
        let brushes = unsafe {
            let collection =
                rt.CreateGradientStopCollection(d2d_stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
            let linear = rt.CreateLinearGradientBrush(
                &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                    startPoint: vec2!(0.0, 0.0),
                    endPoint: vec2!(1.0, 0.0),
                },
                None,
                &collection,
            )?;
            let radial = rt.CreateRadialGradientBrush(
                &D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
                    center: vec2!(0.0, 0.0),
                    gradientOriginOffset: vec2!(0.0, 0.0),
                    radiusX: 1.0,
                    radiusY: 1.0,
                },
                None,
                &collection,
            )?;
            GlowBrushes { linear, radial }
        };
        let key: GlowKey = (
            rgb,
            stops
                .iter()
                .map(|&(p, a)| (p.to_bits(), a.to_bits()))
                .collect(),
        );
        let entry = (key, brushes.clone(), now_tick);
        if self.glow_brushes.len() >= GLOW_BRUSHES {
            let evict = self
                .glow_brushes
                .iter()
                .enumerate()
                .min_by_key(|(_, (_, _, used))| *used)
                .map_or(0, |(i, _)| i);
            self.glow_brushes[evict] = entry;
        } else {
            self.glow_brushes.push(entry);
        }
        Ok(brushes)
    }

    /// Cached multi-stop linear gradient brush for [`Painter::fill_rect_gradient`], with stop
    /// alphas normalized by `max_a` (`> 0`) so callers scale intensity via `SetOpacity`.
    fn linear_grad(
        &mut self,
        ctx: &ID2D1DeviceContext,
        stops: &[(f32, [u8; 4])],
        max_a: u8,
    ) -> windows::core::Result<ID2D1LinearGradientBrush> {
        self.tick = self.tick.wrapping_add(1);
        let now_tick = self.tick;
        let inv_max = 1.0 / f32::from(max_a);
        let norm_alpha = |a: u8| (f32::from(a) * inv_max).clamp(0.0, 1.0);
        let matches = |k: &LinearGradKey| {
            k.len() == stops.len()
                && k.iter().zip(stops).all(|(&(pb, bgr, ab), &(p, bgra))| {
                    pb == p.to_bits()
                        && bgr == [bgra[0], bgra[1], bgra[2]]
                        && ab == norm_alpha(bgra[3]).to_bits()
                })
        };
        if let Some(i) = self.linear_grads.iter().position(|(k, _, _)| matches(k)) {
            self.linear_grads[i].2 = now_tick;
            return Ok(self.linear_grads[i].1.clone());
        }
        let rt: &ID2D1RenderTarget = ctx;
        let to_stop = |&(position, bgra): &(f32, [u8; 4])| {
            let mut c = color(bgra);
            c.a = norm_alpha(bgra[3]);
            D2D1_GRADIENT_STOP { position, color: c }
        };
        let mut stack = [D2D1_GRADIENT_STOP::default(); 8];
        let heap: Vec<D2D1_GRADIENT_STOP>;
        let d2d_stops: &[D2D1_GRADIENT_STOP] = if stops.len() <= stack.len() {
            for (dst, s) in stack.iter_mut().zip(stops) {
                *dst = to_stop(s);
            }
            &stack[..stops.len()]
        } else {
            heap = stops.iter().map(to_stop).collect();
            &heap
        };
        // SAFETY: live device context; `d2d_stops` outlive `CreateGradientStopCollection`.
        let brush = unsafe {
            let collection =
                rt.CreateGradientStopCollection(d2d_stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
            rt.CreateLinearGradientBrush(
                &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                    startPoint: vec2!(0.0, 0.0),
                    endPoint: vec2!(1.0, 0.0),
                },
                None,
                &collection,
            )?
        };
        let key: LinearGradKey = stops
            .iter()
            .map(|&(p, bgra)| {
                (
                    p.to_bits(),
                    [bgra[0], bgra[1], bgra[2]],
                    norm_alpha(bgra[3]).to_bits(),
                )
            })
            .collect();
        let entry = (key, brush.clone(), now_tick);
        if self.linear_grads.len() >= LINEAR_GRADS {
            let evict = self
                .linear_grads
                .iter()
                .enumerate()
                .min_by_key(|(_, (_, _, used))| *used)
                .map_or(0, |(i, _)| i);
            self.linear_grads[evict] = entry;
        } else {
            self.linear_grads.push(entry);
        }
        Ok(brush)
    }

    /// Cached 9-stop radial vignette brush for `(center, edge)` in [`crate::backdrop::DIM_RGB`],
    /// keyed by scale-normalized `(center / scale, edge / scale)` so proportional fade frames
    /// share a single COM brush via `SetOpacity(scale / base_scale)`.
    ///
    /// First use for a ratio builds stops at the requested `(center, edge)` with `opacity = 1.0`
    /// (preserving bit-exact 8-bit LUT values for steady-state and single-frame renders); fading
    /// down reuses that brush directly, and fading up upgrades the slot in place to a
    /// unit-scaled (`base_scale = 1.0`) brush so every remaining fade frame hits cache.
    fn vignette(
        &mut self,
        ctx: &ID2D1DeviceContext,
        center: f32,
        edge: f32,
    ) -> windows::core::Result<(ID2D1RadialGradientBrush, f32)> {
        let scale = center.max(edge);
        let quant = |v: f32| (v.clamp(0.0, 1.0) * 65535.0).round() as u32;
        let norm_center = (center / scale).clamp(0.0, 1.0);
        let norm_edge = (edge / scale).clamp(0.0, 1.0);
        let key = [quant(norm_center), quant(norm_edge)];
        self.tick = self.tick.wrapping_add(1);
        let now_tick = self.tick;
        let existing = self.vignettes.iter().position(|(k, _, _, _)| *k == key);
        if let Some(i) = existing {
            let base_scale = self.vignettes[i].1;
            if scale <= base_scale + 1e-6 {
                self.vignettes[i].3 = now_tick;
                let opacity = (scale / base_scale).clamp(0.0, 1.0);
                return Ok((self.vignettes[i].2.clone(), opacity));
            }
        }
        // First build for this ratio keeps exact stops (`opacity = 1.0`); an upward fade
        // upgrades the existing slot to unit scale (`base_scale = 1.0`) once.
        let (stop_center, stop_edge, base_scale, opacity) = if existing.is_some() && scale <= 1.0 {
            (norm_center, norm_edge, 1.0, scale)
        } else {
            (center.clamp(0.0, 1.0), edge.clamp(0.0, 1.0), scale, 1.0)
        };
        let rt: &ID2D1RenderTarget = ctx;
        let [r, g, b] = crate::backdrop::DIM_RGB.map(|c| f32::from(c) / 255.0);
        let stops = VIGNETTE_STOP_DISTANCES.map(|d| {
            let t = crate::backdrop::vignette_t(0.50 + d * 0.84, 0.48);
            let a = (stop_center + (stop_edge - stop_center) * t).clamp(0.0, 1.0);
            D2D1_GRADIENT_STOP {
                position: d,
                color: D2D1_COLOR_F { r, g, b, a },
            }
        });
        // SAFETY: live device context; `stops` outlive `CreateGradientStopCollection`.
        let brush = unsafe {
            let collection =
                rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
            rt.CreateRadialGradientBrush(
                &D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
                    center: vec2!(0.50, 0.48),
                    gradientOriginOffset: vec2!(0.0, 0.0),
                    radiusX: 0.84,
                    radiusY: 0.82,
                },
                None,
                &collection,
            )?
        };
        let entry = (key, base_scale, brush.clone(), now_tick);
        if let Some(i) = existing {
            self.vignettes[i] = entry;
        } else if self.vignettes.len() >= VIGNETTES {
            let evict = self
                .vignettes
                .iter()
                .enumerate()
                .min_by_key(|(_, (_, _, _, used))| *used)
                .map_or(0, |(i, _)| i);
            self.vignettes[evict] = entry;
        } else {
            self.vignettes.push(entry);
        }
        Ok((brush, opacity))
    }

    /// The brushes repeating `dash` pixels of `bgra` then `gap` clear ones, across and
    /// down; both start with the dash at 0.
    fn dash_tiles(
        &mut self,
        ctx: &ID2D1DeviceContext,
        dash: u32,
        gap: u32,
        bgra: [u8; 4],
    ) -> Result<DashBrushes, WinError> {
        let key = ([dash, gap], bgra);
        if let Some((_, b)) = self.dash_tiles.iter().find(|(k, _)| *k == key) {
            return Ok(b.clone());
        }
        let [b, g, r, a] = bgra;
        let pre = |c: u8| ((u32::from(c) * u32::from(a) + 127) / 255) as u8;
        let on = [pre(b), pre(g), pre(r), a];
        let period = dash + gap;
        let pixels: Vec<u8> = (0..period)
            .flat_map(|i| if i < dash { on } else { [0; 4] })
            .collect();
        let tile = |w: u32, h: u32| -> Result<ID2D1BitmapBrush1, WinError> {
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                ..Default::default()
            };
            let brush = D2D1_BITMAP_BRUSH_PROPERTIES1 {
                extendModeX: D2D1_EXTEND_MODE_WRAP,
                extendModeY: D2D1_EXTEND_MODE_WRAP,
                interpolationMode: D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
            };
            // SAFETY: `pixels` holds `w * h` pixels (one row across, or a column of
            // one-pixel rows down), as the pitch says; the properties outlive the calls.
            unsafe {
                ctx.CreateBitmap(
                    D2D_SIZE_U {
                        width: w,
                        height: h,
                    },
                    Some(pixels.as_ptr().cast()),
                    w * 4,
                    &props,
                )
                .and_then(|bitmap| ctx.CreateBitmapBrush(&bitmap, Some(&brush), None))
            }
            .map_err(win("render: dash tile"))
        };
        let made = DashBrushes {
            across: tile(period, 1)?,
            down: tile(1, period)?,
        };
        self.dash_tiles.push((key, made.clone()));
        Ok(made)
    }

    fn geometry(
        &mut self,
        factory: &ID2D1Factory1,
        key: GeometryKey,
        make: impl FnOnce(&ID2D1Factory1) -> windows::core::Result<ID2D1Geometry>,
    ) -> Result<ID2D1Geometry, WinError> {
        self.shared.borrow_mut().geometry(factory, key, make)
    }

    fn dashed(
        &mut self,
        factory: &ID2D1Factory1,
        dashes: Dashes,
    ) -> Result<ID2D1StrokeStyle, WinError> {
        self.shared.borrow_mut().dashed(factory, dashes)
    }
}

/// Converts BGRA with straight alpha to Direct2D's colour.
fn color(bgra: [u8; 4]) -> D2D1_COLOR_F {
    let [b, g, r, a] = bgra.map(|c| f32::from(c) / 255.0);
    D2D1_COLOR_F { r, g, b, a }
}

fn rect(r: RectF) -> D2D_RECT_F {
    D2D_RECT_F {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    }
}

fn rounded(r: RectF, radius: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT {
        rect: rect(r),
        radiusX: radius,
        radiusY: radius,
    }
}

fn ellipse(center: PointF, rx: f32, ry: f32) -> D2D1_ELLIPSE {
    D2D1_ELLIPSE {
        point: vec2!(center.x, center.y),
        radiusX: rx,
        radiusY: ry,
    }
}

/// Appends `points` to an open figure on `sink` using a stack buffer (no heap allocation).
///
/// # Safety
/// `sink` must have an open figure (between `BeginFigure` and `EndFigure`).
pub(crate) unsafe fn add_lines_chunked(sink: &ID2D1GeometrySink, points: &[PointF]) {
    let mut buf = [vec2!(0.0, 0.0); 64];
    for chunk in points.chunks(buf.len()) {
        for (dst, p) in buf.iter_mut().zip(chunk) {
            *dst = vec2!(p.x, p.y);
        }
        // SAFETY: caller ensures `sink` has an open figure; `buf` outlives `AddLines`.
        unsafe { sink.AddLines(&buf[..chunk.len()]) };
    }
}

/// Stack-backed clip stack so normal frames (depth <= 8) never heap-allocate.
#[derive(Default)]
pub(crate) struct ClipStack {
    inline: [RectF; 8],
    len: usize,
    overflow: Vec<RectF>,
}

impl ClipStack {
    #[inline]
    fn push(&mut self, r: RectF) {
        if self.len < self.inline.len() {
            self.inline[self.len] = r;
            self.len += 1;
        } else {
            self.overflow.push(r);
        }
    }

    #[inline]
    fn pop(&mut self) {
        if !self.overflow.is_empty() {
            self.overflow.pop();
        } else if self.len > 0 {
            self.len -= 1;
        }
    }

    #[inline]
    fn last(&self) -> Option<RectF> {
        if let Some(&r) = self.overflow.last() {
            Some(r)
        } else if self.len > 0 {
            Some(self.inline[self.len - 1])
        } else {
            None
        }
    }

    #[inline]
    pub(crate) fn iter(&self) -> impl Iterator<Item = RectF> + '_ {
        self.inline[..self.len]
            .iter()
            .copied()
            .chain(self.overflow.iter().copied())
    }
}

/// A preview may draw a button inside a fade, so each needs its own
/// layer. Reuse both for the animation, then let the target release them.
#[derive(Default)]
pub(crate) struct PreviewLayers {
    fade: Option<ID2D1Layer>,
    border: Option<ID2D1Layer>,
}

/// Paints into a [`Target`] between [`Target::begin`] and [`Painter::finish`].
///
/// Coordinates are physical pixels; pixel `(x, y)` covers `x..x+1`, `y..y+1`, so a crisp
/// 1-pixel stroke lies on half-pixel coordinates. Colours are `[b, g, r, a]` with straight
/// (not premultiplied) alpha, as [`snip_win::accent_color`] gives them.
///
/// Drawing calls do not fail one by one: errors are collected and returned by
/// [`Painter::finish`].
pub struct Painter<'a> {
    target: &'a mut Target,
    error: Option<WinError>,
    open: bool,
    /// The clips of [`Painter::clip`] in force, in target pixels, each inside the one
    /// before: the last one counts.
    clips: ClipStack,
    /// Current 2D affine transform `[M11, M12, M21, M22, M31, M32]` mirrored from `ctx`,
    /// avoiding COM `GetTransform` calls on every visibility/clip query.
    transform: [f32; 6],
    /// Layers pushed by [`Painter::opacity`] and [`Painter::clip_round_rect`] now: a blur
    /// cannot be made inside one.
    layers: u32,
    /// This frame belongs to the corner preview.
    preview: bool,
    /// It paints into a surface ([`Target::surface_area`]): `new` pushed its clip and moved
    /// the painting.
    surface: bool,
    /// The whole painting this one is a band of (a flattening too large for one target),
    /// in drawing coordinates: blurs are worked out over it, as one painting of it works
    /// them out, and only drawn here ([`Painter::set_band_of`]).
    band_of: Option<snip_geometry::Rect>,
    /// The size of the bitmap being painted into instead of the target, inside
    /// [`Painter::offscreen`]: what is skipped as unseen is measured against it.
    offscreen_size: Option<snip_geometry::Size>,
    /// Whether a picture drawn scaled by the high-quality filter, or Spotlight's layer, may
    /// still be waiting in Direct2D's batch ([`Painter::settle_filtered`]).
    filtered: bool,
}

impl<'a> Painter<'a> {
    pub(crate) fn new(target: &'a mut Target) -> Painter<'a> {
        target.res.ink.next_frame();
        // SAFETY: the context has a target bitmap; EndDraw follows in `end`.
        unsafe { target.res.ctx.BeginDraw() };
        let surface = target.surface_area();
        let origin = target.surface_origin();
        let mut clips = ClipStack::default();
        let mut transform = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
        if let Some(area) = surface {
            // Where the surface's own (0, 0) is: the area's corner, unless only a part of
            // the surface is painted ([`Target::begin_area`]).
            let (ox, oy) = origin.unwrap_or((area.left, area.top));
            // A surface's pixels may lie anywhere in what the context paints into, among
            // other surfaces' (DirectComposition's atlas): painting is moved there and kept
            // to them, the clip as the outermost of [`Painter::clip`]'s.
            transform[4] = ox;
            transform[5] = oy;
            let mut m = D2D1_BRUSH_PROPERTIES::default().transform;
            m.M11 = 1.0;
            m.M22 = 1.0;
            m.M31 = ox;
            m.M32 = oy;
            // SAFETY: between BeginDraw and EndDraw; the clip is popped in `end`.
            unsafe {
                target
                    .res
                    .ctx
                    .PushAxisAlignedClip(&rect(area), D2D1_ANTIALIAS_MODE_ALIASED);
                target.res.ctx.SetTransform(&m);
            }
            clips.push(area);
        }
        Painter {
            target,
            error: None,
            open: true,
            clips,
            transform,
            layers: 0,
            preview: false,
            surface: surface.is_some(),
            band_of: None,
            offscreen_size: None,
            filtered: false,
        }
    }

    /// What can be seen of the painting, in pixels of what is painted into: the innermost
    /// clip, or all of the target (or of the bitmap of [`Painter::offscreen`]).
    fn seen(&self) -> RectF {
        self.clips.last().unwrap_or_else(|| {
            let s = self.offscreen_size.unwrap_or_else(|| self.target.size());
            RectF {
                left: 0.0,
                top: 0.0,
                right: s.w as f32,
                bottom: s.h as f32,
            }
        })
    }

    /// This painting is the part of the painting of `whole` (drawing coordinates) that its
    /// target covers: each blur that shows here is worked out over all of `whole` it covers,
    /// as the painting of `whole` would, so the band's pixels are that painting's.
    pub(crate) fn set_band_of(&mut self, whole: snip_geometry::Rect) {
        self.band_of = Some(whole);
    }

    /// See [`Painter::set_band_of`].
    pub(crate) fn band_of(&self) -> Option<snip_geometry::Rect> {
        self.band_of
    }

    #[inline]
    pub(crate) fn set_transform(&mut self, t: [f32; 6]) {
        let mut m = D2D1_BRUSH_PROPERTIES::default().transform;
        m.M11 = t[0];
        m.M12 = t[1];
        m.M21 = t[2];
        m.M22 = t[3];
        m.M31 = t[4];
        m.M32 = t[5];
        self.transform = t;
        // SAFETY: plain values into a live context.
        unsafe { self.target.res.ctx.SetTransform(&m) };
    }

    /// Ends painting. Returns the first error of this painting, if any.
    pub fn finish(mut self) -> Result<(), WinError> {
        self.end()
    }

    fn end(&mut self) -> Result<(), WinError> {
        if !self.open {
            return Ok(());
        }
        self.open = false;
        if self.surface {
            let mut none = D2D1_BRUSH_PROPERTIES::default().transform;
            none.M11 = 1.0;
            none.M22 = 1.0;
            self.transform = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
            // SAFETY: pops the clip pushed in `new` (every other clip was popped by the call
            // that pushed it); the transform goes back to none for the next painting.
            unsafe {
                self.target.res.ctx.PopAxisAlignedClip();
                self.target.res.ctx.SetTransform(&none);
            }
        }
        // SAFETY: BeginDraw was called in `new`; this is the matching EndDraw.
        let ended = unsafe { self.target.res.ctx.EndDraw(None, None) };
        if let Err(e) = &ended
            && is_loss(e.code().0)
        {
            self.target.dev.mark_lost();
        }
        let ended = ended.map_err(win("render: EndDraw"));
        let shown = self.target.end_surface();
        match self.error.take() {
            Some(e) => Err(e),
            None => ended.and(shown),
        }
    }

    pub(crate) fn fail(&mut self, e: WinError) {
        self.error.get_or_insert(e);
    }

    #[inline]
    fn set_color(&mut self, bgra: [u8; 4]) {
        if self.target.res.last_color == Some(bgra) {
            return;
        }
        self.target.res.last_color = Some(bgra);
        // SAFETY: a plain value into a live brush.
        unsafe { self.target.res.brush.SetColor(&color(bgra)) };
    }

    /// Fills everything, also the clip's outside, with `bgra`, replacing what was there.
    pub fn clear(&mut self, bgra: [u8; 4]) {
        // SAFETY: drawing between BeginDraw and EndDraw.
        unsafe { self.target.res.ctx.Clear(Some(&color(bgra))) };
    }

    /// Fills `r`.
    pub fn fill_rect(&mut self, r: RectF, bgra: [u8; 4]) {
        self.set_color(bgra);
        let res = &self.target.res;
        // SAFETY: drawing between BeginDraw and EndDraw with live resources.
        unsafe { res.ctx.FillRectangle(&rect(r), &res.brush) };
    }

    /// Strokes the outline of `r`, centred on its edges.
    pub fn stroke_rect(&mut self, r: RectF, width: f32, bgra: [u8; 4]) {
        self.set_color(bgra);
        let res = &self.target.res;
        // SAFETY: as in `fill_rect`.
        unsafe {
            res.ctx
                .DrawRectangle(&rect(r), &res.brush, width, None::<&ID2D1StrokeStyle>)
        };
    }

    /// Strokes the outline of `r` dashed by `dashes`, centred on its edges, with square-cut
    /// dashes. Each edge is a band `width` wide filled with the pattern repeated (a cached
    /// tile, so the cost does not grow with the outline's length as a dashed stroke's does):
    /// the top from the top-left corner rightwards, then clockwise the right edge from the
    /// top-right corner down, the bottom from the bottom-right corner leftwards and the left
    /// edge from the bottom-left corner up, each `dashes.offset` into the pattern. So each
    /// corner starts a dash, and an edge's dashes stay put while the opposite edge moves.
    /// Dashes and gaps are rounded to whole pixels; for crisp dashes, `r` lies `width / 2`
    /// inside whole pixels.
    pub fn stroke_rect_dashed(&mut self, r: RectF, width: f32, dashes: Dashes, bgra: [u8; 4]) {
        self.stroke_rect_dashed_faded(r, width, dashes, bgra, 1.0);
    }

    /// [`Painter::stroke_rect_dashed`] at `opacity` (0.0 to 1.0), through the cached
    /// tile's own opacity: no layer and no tile per opacity while the outline fades.
    pub(crate) fn stroke_rect_dashed_faded(
        &mut self,
        r: RectF,
        width: f32,
        dashes: Dashes,
        bgra: [u8; 4],
        opacity: f32,
    ) {
        let o = r.grow(width / 2.0);
        if width <= 0.0 || opacity <= 0.0 || !self.visible(o) {
            return;
        }
        let px = |v: f32| (v * width).round().max(0.0) as u32;
        let (dash, gap) = (px(dashes.dash).max(1), px(dashes.gap));
        let period = (dash + gap) as f32;
        let skip = (dashes.offset * width).rem_euclid(period);
        let res = &mut self.target.res;
        let tiles = match res.formats.dash_tiles(&res.ctx, dash, gap, bgra) {
            Ok(t) => t,
            Err(e) => return self.fail(e),
        };
        let dash = dash as f32;
        // Each band, its tile, and where the pattern starts along it (`x` across, `y` down).
        let bands = [
            (
                RectF {
                    bottom: (o.top + width).min(o.bottom),
                    ..o
                },
                &tiles.across,
                o.left - skip,
                0.0,
            ),
            (
                RectF {
                    left: (o.right - width).max(o.left),
                    ..o
                },
                &tiles.down,
                0.0,
                o.top - skip,
            ),
            (
                RectF {
                    top: (o.bottom - width).max(o.top),
                    ..o
                },
                &tiles.across,
                o.right - dash + skip,
                0.0,
            ),
            (
                RectF {
                    right: (o.left + width).min(o.right),
                    ..o
                },
                &tiles.down,
                0.0,
                o.bottom - dash + skip,
            ),
        ];
        for (band, brush, x, y) in bands {
            if band.left >= band.right || band.top >= band.bottom || !self.visible(band) {
                continue;
            }
            let mut at = D2D1_BRUSH_PROPERTIES::default().transform;
            at.M11 = 1.0;
            at.M22 = 1.0;
            at.M31 = x;
            at.M32 = y;
            let res = &self.target.res;
            // SAFETY: plain values into a live brush of this device; drawing as in
            // `fill_rect`. The tiles are shared, so their opacity goes back to 1 after.
            unsafe {
                brush.SetTransform(&at);
                brush.SetOpacity(opacity.min(1.0));
                res.ctx.FillRectangle(&rect(band), brush);
                brush.SetOpacity(1.0);
            }
        }
    }

    /// Fills `r` with corners rounded to `radius`.
    pub fn fill_round_rect(&mut self, r: RectF, radius: f32, bgra: [u8; 4]) {
        self.set_color(bgra);
        let res = &self.target.res;
        // SAFETY: as in `fill_rect`.
        unsafe {
            res.ctx
                .FillRoundedRectangle(&rounded(r, radius), &res.brush)
        };
    }

    /// Fills `r` with corners rounded to `radius` in a vertical gradient from `top` at its
    /// top edge to `bottom` at its bottom edge. The same colour twice is a plain fill.
    pub(crate) fn fill_round_rect_vertical(
        &mut self,
        r: RectF,
        radius: f32,
        top: [u8; 4],
        bottom: [u8; 4],
    ) {
        if top == bottom {
            return self.fill_round_rect(r, radius, top);
        }
        if !self.visible(r) {
            return;
        }
        let res = &mut self.target.res;
        let brush = match res.formats.vgrad(&res.ctx, top, bottom) {
            Ok(b) => b,
            Err(e) => return self.fail(win("render: gradient")(e)),
        };
        // SAFETY: plain values into a live brush of this device between BeginDraw and EndDraw.
        unsafe {
            brush.SetStartPoint(vec2!(r.left, r.top));
            brush.SetEndPoint(vec2!(r.left, r.bottom));
            res.ctx.FillRoundedRectangle(&rounded(r, radius), &brush);
        }
    }

    /// Fills `r` with a linear gradient running from `start` to `end` through `stops`
    /// (`(position, [b, g, r, a])`, positions 0.0 to 1.0).
    pub(crate) fn fill_rect_gradient(
        &mut self,
        r: RectF,
        start: PointF,
        end: PointF,
        stops: &[(f32, [u8; 4])],
    ) {
        if stops.is_empty() || !self.visible(r) {
            return;
        }
        let max_a = stops.iter().map(|(_, bgra)| bgra[3]).max().unwrap_or(0);
        if max_a == 0 {
            return;
        }
        let res = &mut self.target.res;
        let brush = match res.formats.linear_grad(&res.ctx, stops, max_a) {
            Ok(b) => b,
            Err(e) => return self.fail(win("render: gradient")(e)),
        };
        let opacity = f32::from(max_a) / 255.0;
        // SAFETY: plain values into a live cached brush of this device between BeginDraw and EndDraw.
        unsafe {
            brush.SetStartPoint(vec2!(start.x, start.y));
            brush.SetEndPoint(vec2!(end.x, end.y));
            brush.SetOpacity(opacity);
            res.ctx.FillRectangle(&rect(r), &brush);
        }
    }

    /// Strokes the outline of `r` with corners rounded to `radius`, centred on its edges.
    pub fn stroke_round_rect(&mut self, r: RectF, radius: f32, width: f32, bgra: [u8; 4]) {
        self.set_color(bgra);
        let res = &self.target.res;
        // SAFETY: as in `fill_rect`.
        unsafe {
            res.ctx.DrawRoundedRectangle(
                &rounded(r, radius),
                &res.brush,
                width,
                None::<&ID2D1StrokeStyle>,
            )
        };
    }

    /// A straight line with flat ends.
    pub fn line(&mut self, a: PointF, b: PointF, width: f32, bgra: [u8; 4]) {
        self.set_color(bgra);
        let res = &self.target.res;
        // SAFETY: as in `fill_rect`.
        unsafe {
            res.ctx.DrawLine(
                vec2!(a.x, a.y),
                vec2!(b.x, b.y),
                &res.brush,
                width,
                None::<&ID2D1StrokeStyle>,
            )
        };
    }

    /// Lines through `points` with round joins and ends; `closed` joins the last point to
    /// the first. Fewer than two points draw nothing.
    pub fn polyline(&mut self, points: &[PointF], width: f32, bgra: [u8; 4], closed: bool) {
        let style = self.target.res.round.clone();
        self.stroke_path(&[points], width, bgra, closed, &style);
    }

    /// A straight line from `a` to `b` with round ends, as [`Painter::polyline`] of the two
    /// points draws it, without making a path geometry for it each time.
    pub fn round_line(&mut self, a: PointF, b: PointF, width: f32, bgra: [u8; 4]) {
        self.set_color(bgra);
        let res = &self.target.res;
        // SAFETY: drawing with live resources of this device between BeginDraw and EndDraw.
        unsafe {
            res.ctx.DrawLine(
                vec2!(a.x, a.y),
                vec2!(b.x, b.y),
                &res.brush,
                width,
                &res.round,
            )
        };
    }

    /// Several open [`Painter::polyline`]s stroked as one shape: where they overlap they are
    /// painted once, so a see-through colour does not darken there.
    pub fn polylines(&mut self, lines: &[&[PointF]], width: f32, bgra: [u8; 4]) {
        let style = self.target.res.round.clone();
        self.stroke_path(lines, width, bgra, false, &style);
    }

    /// Lines through `points` dashed by `dashes`, as [`Painter::polyline`] but with mitred
    /// joins (bevelled where sharp). The pattern starts at the first point.
    pub fn polyline_dashed(
        &mut self,
        points: &[PointF],
        width: f32,
        dashes: Dashes,
        bgra: [u8; 4],
        closed: bool,
    ) {
        let res = &mut self.target.res;
        match res.formats.dashed(&res.factory, dashes) {
            Ok(style) => self.stroke_path(&[points], width, bgra, closed, &style),
            Err(e) => self.fail(e),
        }
    }

    /// Builds a closed `ID2D1PathGeometry` holding one figure for each slice in `lines` with
    /// at least two points, so callers can stroke the same geometry multiple times (e.g. dark
    /// halo then white stroke) without building it twice. Returns `None` if no slice has >= 2
    /// points or on factory error (reported by [`Painter::finish`]).
    pub(crate) fn build_polylines(
        &mut self,
        lines: &[&[PointF]],
        closed: bool,
    ) -> Option<ID2D1PathGeometry> {
        if !lines.iter().any(|points| points.len() >= 2) {
            return None;
        }
        let end = if closed {
            D2D1_FIGURE_END_CLOSED
        } else {
            D2D1_FIGURE_END_OPEN
        };
        // SAFETY: the geometry is filled and closed before it is returned; each stack chunk
        // outlives the `AddLines` call that reads it.
        let made = unsafe {
            self.target
                .res
                .factory
                .CreatePathGeometry()
                .and_then(|geometry| {
                    let sink = geometry.Open()?;
                    for points in lines {
                        if let [first, rest @ ..] = *points
                            && !rest.is_empty()
                        {
                            sink.BeginFigure(vec2!(first.x, first.y), D2D1_FIGURE_BEGIN_HOLLOW);
                            add_lines_chunked(&sink, rest);
                            sink.EndFigure(end);
                        }
                    }
                    sink.Close()?;
                    Ok(geometry)
                })
        };
        match made {
            Ok(g) => Some(g.into()),
            Err(e) => {
                self.fail(win("render: polyline")(e));
                None
            }
        }
    }

    /// Strokes a previously built [`ID2D1PathGeometry`] with round caps and joins.
    pub(crate) fn stroke_path_round(
        &mut self,
        geometry: &ID2D1PathGeometry,
        width: f32,
        bgra: [u8; 4],
    ) {
        self.set_color(bgra);
        let res = &self.target.res;
        // SAFETY: drawing a closed geometry of this factory between BeginDraw and EndDraw.
        unsafe {
            res.ctx
                .DrawGeometry(geometry, &res.brush, width, &res.round)
        };
    }

    /// Strokes one geometry with a figure for each of `lines` that has two points or more.
    fn stroke_path(
        &mut self,
        lines: &[&[PointF]],
        width: f32,
        bgra: [u8; 4],
        closed: bool,
        style: &ID2D1StrokeStyle,
    ) {
        let Some(geometry) = self.build_polylines(lines, closed) else {
            return;
        };
        self.set_color(bgra);
        let res = &self.target.res;
        // SAFETY: drawing a closed geometry of this factory between BeginDraw and EndDraw.
        unsafe { res.ctx.DrawGeometry(&geometry, &res.brush, width, style) };
    }

    /// Fills the ellipse at `center` with radii `rx`, `ry`.
    pub fn fill_ellipse(&mut self, center: PointF, rx: f32, ry: f32, bgra: [u8; 4]) {
        self.set_color(bgra);
        let res = &self.target.res;
        // SAFETY: as in `fill_rect`.
        unsafe { res.ctx.FillEllipse(&ellipse(center, rx, ry), &res.brush) };
    }

    /// Strokes the outline of the ellipse at `center` with radii `rx`, `ry`.
    pub fn stroke_ellipse(&mut self, center: PointF, rx: f32, ry: f32, width: f32, bgra: [u8; 4]) {
        self.set_color(bgra);
        let res = &self.target.res;
        // SAFETY: as in `fill_rect`.
        unsafe {
            res.ctx.DrawEllipse(
                &ellipse(center, rx, ry),
                &res.brush,
                width,
                None::<&ID2D1StrokeStyle>,
            )
        };
    }

    /// Fills `outer` except inside the rectangle `hole`, with up to four rectangles: what
    /// [`Painter::fill_with_hole`] paints for a rectangular hole, without building a
    /// geometry the size of `outer` (which Direct2D's hardware path fills slowly: about
    /// 2 ms a frame at 4K, measured 2026-11-22). Both should lie on whole pixels; the hole
    /// may reach past `outer`.
    pub fn fill_around(&mut self, outer: RectF, hole: RectF, bgra: [u8; 4]) {
        let clamp_x = |x: f32| x.clamp(outer.left, outer.right);
        let clamp_y = |y: f32| y.clamp(outer.top, outer.bottom);
        let (left, right) = (clamp_x(hole.left), clamp_x(hole.right));
        let (top, bottom) = (clamp_y(hole.top), clamp_y(hole.bottom));
        if left >= right || top >= bottom {
            self.fill_rect(outer, bgra);
            return;
        }
        let bands = [
            RectF {
                bottom: top,
                ..outer
            },
            RectF {
                top: bottom,
                ..outer
            },
            RectF {
                left: outer.left,
                top,
                right: left,
                bottom,
            },
            RectF {
                left: right,
                top,
                right: outer.right,
                bottom,
            },
        ];
        for r in bands {
            if r.left < r.right && r.top < r.bottom {
                self.fill_rect(r, bgra);
            }
        }
    }

    /// Fills `outer` except inside the polygon `hole` (even-odd: where they overlap stays
    /// unpainted). With fewer than three hole points it fills all of `outer`.
    pub fn fill_with_hole(&mut self, outer: RectF, hole: &[PointF], bgra: [u8; 4]) {
        self.set_color(bgra);
        let corners = [
            vec2!(outer.left, outer.top),
            vec2!(outer.right, outer.top),
            vec2!(outer.right, outer.bottom),
            vec2!(outer.left, outer.bottom),
        ];
        let res = &self.target.res;
        // SAFETY: the geometry is filled and closed before it is drawn; the point arrays
        // outlive the calls that read them.
        let drawn = unsafe {
            res.factory.CreatePathGeometry().and_then(|geometry| {
                let sink = geometry.Open()?;
                sink.SetFillMode(D2D1_FILL_MODE_ALTERNATE);
                sink.BeginFigure(corners[0], D2D1_FIGURE_BEGIN_FILLED);
                sink.AddLines(&corners[1..]);
                sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                if let [first, rest @ ..] = hole
                    && rest.len() >= 2
                {
                    sink.BeginFigure(vec2!(first.x, first.y), D2D1_FIGURE_BEGIN_FILLED);
                    add_lines_chunked(&sink, rest);
                    sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                }
                sink.Close()?;
                res.ctx
                    .FillGeometry(&geometry, &res.brush, None::<&ID2D1Brush>);
                Ok(())
            })
        };
        if let Err(e) = drawn {
            self.fail(win("render: fill_with_hole")(e));
        }
    }

    /// Reuses or builds the 9-stop radial vignette brush mapped across `monitor`
    /// (`center = (left + 0.50 * w, top + 0.48 * h)`, `radiusX = 0.84 * w`, `radiusY = 0.82 * h`).
    fn vignette_brush(
        &mut self,
        monitor: RectF,
        center: f32,
        edge: f32,
    ) -> Option<ID2D1RadialGradientBrush> {
        let (w, h) = (monitor.right - monitor.left, monitor.bottom - monitor.top);
        if w <= 0.0 || h <= 0.0 || center.max(edge) <= 0.0 {
            return None;
        }
        let res = &mut self.target.res;
        let (brush, opacity) = match res.formats.vignette(&res.ctx, center, edge) {
            Ok(b) => b,
            Err(e) => {
                self.fail(win("render: vignette brush")(e));
                return None;
            }
        };
        // SAFETY: plain values into a live brush of this device between BeginDraw and EndDraw.
        unsafe {
            brush.SetCenter(vec2!(monitor.left + 0.50 * w, monitor.top + 0.48 * h));
            brush.SetRadiusX(0.84 * w);
            brush.SetRadiusY(0.82 * h);
            brush.SetOpacity(opacity);
        }
        Some(brush)
    }

    /// Fills `area` with the Studio Vignette radial scrim aligned to `monitor`, interpolating
    /// opacity from `center` to `edge` along [`crate::backdrop::vignette_t`].
    pub fn fill_vignette_rect(&mut self, monitor: RectF, area: RectF, center: f32, edge: f32) {
        if area.left >= area.right || area.top >= area.bottom || !self.visible(area) {
            return;
        }
        let Some(brush) = self.vignette_brush(monitor, center, edge) else {
            return;
        };
        // SAFETY: drawing between BeginDraw and EndDraw with live resources of this device.
        unsafe { self.target.res.ctx.FillRectangle(&rect(area), &brush) };
    }

    /// Fills `monitor` except inside the rectangle `hole` using the Studio Vignette radial
    /// scrim aligned to `monitor` (up to four bands, as [`Painter::fill_around`]).
    pub fn fill_vignette_around(&mut self, monitor: RectF, hole: RectF, center: f32, edge: f32) {
        let clamp_x = |x: f32| x.clamp(monitor.left, monitor.right);
        let clamp_y = |y: f32| y.clamp(monitor.top, monitor.bottom);
        let (left, right) = (clamp_x(hole.left), clamp_x(hole.right));
        let (top, bottom) = (clamp_y(hole.top), clamp_y(hole.bottom));
        if left >= right || top >= bottom {
            self.fill_vignette_rect(monitor, monitor, center, edge);
            return;
        }
        let bands = [
            RectF {
                bottom: top,
                ..monitor
            },
            RectF {
                top: bottom,
                ..monitor
            },
            RectF {
                left: monitor.left,
                top,
                right: left,
                bottom,
            },
            RectF {
                left: right,
                top,
                right: monitor.right,
                bottom,
            },
        ];
        if !bands
            .iter()
            .any(|r| r.left < r.right && r.top < r.bottom && self.visible(*r))
        {
            return;
        }
        let Some(brush) = self.vignette_brush(monitor, center, edge) else {
            return;
        };
        let ctx = &self.target.res.ctx;
        for r in bands {
            if r.left < r.right && r.top < r.bottom && self.visible(r) {
                // SAFETY: drawing between BeginDraw and EndDraw with live resources of this device.
                unsafe { ctx.FillRectangle(&rect(r), &brush) };
            }
        }
    }

    /// Fills `monitor` except inside the polygon `hole` (even-odd, as [`Painter::fill_with_hole`])
    /// using the Studio Vignette radial scrim aligned to `monitor`.
    pub fn fill_vignette_with_hole(
        &mut self,
        monitor: RectF,
        hole: &[PointF],
        center: f32,
        edge: f32,
    ) {
        if !self.visible(monitor) {
            return;
        }
        let Some(brush) = self.vignette_brush(monitor, center, edge) else {
            return;
        };
        let corners = [
            vec2!(monitor.left, monitor.top),
            vec2!(monitor.right, monitor.top),
            vec2!(monitor.right, monitor.bottom),
            vec2!(monitor.left, monitor.bottom),
        ];
        let res = &self.target.res;
        // SAFETY: the geometry is filled and closed before it is drawn; the point arrays
        // outlive the calls that read them.
        let drawn = unsafe {
            res.factory.CreatePathGeometry().and_then(|geometry| {
                let sink = geometry.Open()?;
                sink.SetFillMode(D2D1_FILL_MODE_ALTERNATE);
                sink.BeginFigure(corners[0], D2D1_FIGURE_BEGIN_FILLED);
                sink.AddLines(&corners[1..]);
                sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                if let [first, rest @ ..] = hole
                    && rest.len() >= 2
                {
                    sink.BeginFigure(vec2!(first.x, first.y), D2D1_FIGURE_BEGIN_FILLED);
                    add_lines_chunked(&sink, rest);
                    sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                }
                sink.Close()?;
                res.ctx.FillGeometry(&geometry, &brush, None::<&ID2D1Brush>);
                Ok(())
            })
        };
        if let Err(e) = drawn {
            self.fail(win("render: fill_vignette_with_hole")(e));
        }
    }

    /// Paints with `f`, with every coordinate moved by `dx`, `dy`: for example to paint in
    /// virtual-desktop coordinates into a window whose top-left is at `(-dx, -dy)`.
    pub fn translate(&mut self, dx: f32, dy: f32, f: impl FnOnce(&mut Painter<'a>)) {
        let old = self.transform;
        let moved = [
            old[0],
            old[1],
            old[2],
            old[3],
            old[4] + dx * old[0] + dy * old[2],
            old[5] + dx * old[1] + dy * old[3],
        ];
        self.set_transform(moved);
        f(self);
        self.set_transform(old);
    }

    /// Paints with `f`, with every coordinate scaled by `scale` and then moved by `dx`,
    /// `dy`: a point `q` lands at `q * scale + (dx, dy)` in the coordinates before. Line
    /// widths scale too.
    pub fn scaled(&mut self, scale: f32, dx: f32, dy: f32, f: impl FnOnce(&mut Painter<'a>)) {
        let old = self.transform;
        let m = [
            scale * old[0],
            scale * old[1],
            scale * old[2],
            scale * old[3],
            old[4] + dx * old[0] + dy * old[2],
            old[5] + dx * old[1] + dy * old[3],
        ];
        self.set_transform(m);
        f(self);
        self.set_transform(old);
    }

    /// Paints with `f`, with every coordinate turned by `angle` radians (clockwise on
    /// screen) about `centre`: for a turned shape's rectangle, ellipse and frame. Only the
    /// plain primitives may be used inside (`fill_rect`, `stroke_rect`, `fill_ellipse`,
    /// `stroke_ellipse`, `line`): clipping, text, bitmaps and the culling that skips work
    /// outside the clip assume a painter that only moves and scales.
    pub(crate) fn rotated(&mut self, angle: f32, centre: PointF, f: impl FnOnce(&mut Painter<'a>)) {
        let old = self.transform;
        // The turn R about `centre`, applied before `old` (row vectors: R * old).
        let (sin, cos) = angle.sin_cos();
        let (r11, r12, r21, r22) = (cos, sin, -sin, cos);
        let r31 = centre.x - centre.x * cos + centre.y * sin;
        let r32 = centre.y - centre.x * sin - centre.y * cos;
        let m = [
            r11 * old[0] + r12 * old[2],
            r11 * old[1] + r12 * old[3],
            r21 * old[0] + r22 * old[2],
            r21 * old[1] + r22 * old[3],
            r31 * old[0] + r32 * old[2] + old[4],
            r31 * old[1] + r32 * old[3] + old[5],
        ];
        self.set_transform(m);
        f(self);
        self.set_transform(old);
    }

    /// Fills the polygon through `points` (closed, smooth edges). Fewer than three points
    /// fill nothing.
    pub fn fill_polygon(&mut self, points: &[PointF], bgra: [u8; 4]) {
        let [first, rest @ ..] = points else {
            return;
        };
        if rest.len() < 2 {
            return;
        }
        self.set_color(bgra);
        let res = &self.target.res;
        // SAFETY: the geometry is closed before it is filled; each stack chunk outlives
        // the `AddLines` call that reads it.
        let drawn = unsafe {
            res.factory.CreatePathGeometry().and_then(|geometry| {
                let sink = geometry.Open()?;
                sink.BeginFigure(vec2!(first.x, first.y), D2D1_FIGURE_BEGIN_FILLED);
                add_lines_chunked(&sink, rest);
                sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                sink.Close()?;
                res.ctx
                    .FillGeometry(&geometry, &res.brush, None::<&ID2D1Brush>);
                Ok(())
            })
        };
        if let Err(e) = drawn {
            self.fail(win("render: fill_polygon")(e));
        }
    }

    /// Draws the part `src` of `image` (in the image's pixels) into `dest`.
    ///
    /// When `dest` has the size of `src`, pixels are copied unchanged (nearest neighbour);
    /// otherwise they are scaled with high-quality cubic filtering. An image of another
    /// device (from before [`crate::Renderer::recover`]) is skipped and reported by
    /// [`Painter::finish`].
    pub fn bitmap(&mut self, image: &Image, src: Rect, dest: RectF) {
        self.draw_image_part(image, src, dest, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC);
    }

    /// [`Painter::bitmap`] with linear interpolation when scaled: for frames that follow
    /// the wheel, which a frame with [`Painter::bitmap`] replaces once it settles.
    pub fn bitmap_quick(&mut self, image: &Image, src: Rect, dest: RectF) {
        self.draw_image_part(image, src, dest, D2D1_INTERPOLATION_MODE_LINEAR);
    }

    /// [`Painter::bitmap`] scaled with no filtering at all, each pixel a solid block: the
    /// magnifier's cells read straight from a picture.
    pub(crate) fn bitmap_nearest(&mut self, image: &Image, src: Rect, dest: RectF) {
        self.draw_image_part(image, src, dest, D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR);
    }

    fn draw_image_part(
        &mut self,
        image: &Image,
        src: Rect,
        dest: RectF,
        scaled: D2D1_INTERPOLATION_MODE,
    ) {
        if !Rc::ptr_eq(&image.dev, &self.target.dev) {
            self.fail(WinError::new(
                "render: image of another device",
                D2DERR_WRONG_RESOURCE_DOMAIN.0,
            ));
            return;
        }
        let same_size = (dest.right - dest.left - src.width() as f32).abs() < 1e-3
            && (dest.bottom - dest.top - src.height() as f32).abs() < 1e-3;
        let mode = if same_size {
            D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR
        } else {
            scaled
        };
        self.filtered |= mode == D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC;
        if let Some(tiles) = &image.tiles {
            self.draw_tiles(tiles, src, dest, mode);
            return;
        }
        let src = D2D_RECT_F {
            left: src.left as f32,
            top: src.top as f32,
            right: src.right as f32,
            bottom: src.bottom as f32,
        };
        // SAFETY: drawing a bitmap of this device between BeginDraw and EndDraw.
        unsafe {
            self.target.res.ctx.DrawBitmap(
                &image.bitmap,
                Some(&rect(dest)),
                1.0,
                mode,
                Some(&src),
                None,
            )
        };
    }

    /// [`Painter::draw_image_part`] of a picture held in `tiles`: each tile the part `src`
    /// reaches draws what it holds of it, clipped (aliased) to its core where it meets
    /// another tile, so each target pixel comes from one tile. All tiles are drawn under one
    /// transform, from picture pixels counted from `src`'s corner to the target, with no
    /// scaling of their own: the same scale reaches the filters for each (the high-quality
    /// filter's pre-scaling factor is a whole number taken from it), and each pixel is
    /// sampled where the whole picture's drawing samples it. Tiles wholly outside the clip
    /// and the target are skipped, and made (from a picture kept) only when drawn. Painters
    /// only move and scale a picture, never turn it, so the clips stay axis-aligned.
    fn draw_tiles(
        &mut self,
        tiles: &crate::renderer::tiles::Tiles,
        src: Rect,
        dest: RectF,
        mode: D2D1_INTERPOLATION_MODE,
    ) {
        if src.width() == 0 || src.height() == 0 {
            return;
        }
        let sx = (dest.right - dest.left) / src.width() as f32;
        let sy = (dest.bottom - dest.top) / src.height() as f32;
        let shown = self.seen();
        let dev = Rc::clone(&self.target.dev);
        let old = self.transform;
        self.set_transform([
            sx * old[0],
            sx * old[1],
            sy * old[2],
            sy * old[3],
            old[4] + dest.left * old[0] + dest.top * old[2],
            old[5] + dest.left * old[1] + dest.top * old[3],
        ]);
        // An edge of the drawing that is not a cut: far enough out that the clip never
        // reaches the picture's own (antialiased) edge.
        let reach = (src.width() + src.height()) as f32 + 64.0;
        // One side of a tile: what of `src` (`a`..`b`) it holds, counted from `a`, and
        // where its core cuts, when it does inside `src`.
        let part = |held: (u32, u32), core: (u32, u32), a: i32, b: i32| {
            let (core0, core1) = (core.0 as i32, core.1 as i32);
            if core1 <= a || core0 >= b {
                return None;
            }
            let from = a.max(held.0 as i32);
            let to = b.min(held.1 as i32);
            let cut = |c: i32| (c - a) as f32;
            Some((
                from,
                to,
                (core0 > a).then(|| cut(core0)),
                (core1 < b).then(|| cut(core1)),
            ))
        };
        'rows: for (j, row) in tiles.rows.iter().enumerate() {
            let Some((top, bottom, cut_top, cut_bottom)) =
                part(row.held, row.core, src.top, src.bottom)
            else {
                continue;
            };
            for (i, col) in tiles.cols.iter().enumerate() {
                let Some((left, right, cut_left, cut_right)) =
                    part(col.held, col.core, src.left, src.right)
                else {
                    continue;
                };
                let placed = RectF {
                    left: (left - src.left) as f32,
                    top: (top - src.top) as f32,
                    right: (right - src.left) as f32,
                    bottom: (bottom - src.top) as f32,
                };
                let clip = RectF {
                    left: cut_left.unwrap_or(placed.left - reach),
                    top: cut_top.unwrap_or(placed.top - reach),
                    right: cut_right.unwrap_or(placed.right + reach),
                    bottom: cut_bottom.unwrap_or(placed.bottom + reach),
                };
                let on_target = self.to_target(RectF {
                    left: clip.left.max(placed.left),
                    top: clip.top.max(placed.top),
                    right: clip.right.min(placed.right),
                    bottom: clip.bottom.min(placed.bottom),
                });
                if on_target.right <= shown.left
                    || on_target.left >= shown.right
                    || on_target.bottom <= shown.top
                    || on_target.top >= shown.bottom
                {
                    continue;
                }
                let bitmap = match tiles.bitmap(&dev, i, j) {
                    Ok(b) => b,
                    Err(e) => {
                        self.fail(e);
                        break 'rows;
                    }
                };
                let from = D2D_RECT_F {
                    left: (left - col.held.0 as i32) as f32,
                    top: (top - row.held.0 as i32) as f32,
                    right: (right - col.held.0 as i32) as f32,
                    bottom: (bottom - row.held.0 as i32) as f32,
                };
                self.clip(clip, |p| {
                    // SAFETY: drawing a bitmap of this device between BeginDraw and EndDraw.
                    unsafe {
                        p.target.res.ctx.DrawBitmap(
                            &bitmap,
                            Some(&rect(placed)),
                            1.0,
                            mode,
                            Some(&from),
                            None,
                        )
                    };
                });
            }
        }
        self.set_transform(old);
    }

    /// Draws `s` on one line in `r`, centred vertically, placed by `style.align`.
    ///
    /// The layout is made once and kept by the target ([`Painter::layout_of`]), so the
    /// same text in the same style and box costs only its drawing the next time. Text
    /// wholly outside the clip is skipped.
    pub fn text(&mut self, s: &str, r: RectF, style: &TextStyle, bgra: [u8; 4]) {
        self.draw_text(s, r, style, None, bgra, (false, false));
    }

    /// [`Painter::text`] with its digits in tabular figures (OpenType `tnum`), all as wide
    /// as "0", so a number that changes (a zoom percentage) does not shift sideways.
    pub fn text_tabular(&mut self, s: &str, r: RectF, style: &TextStyle, bgra: [u8; 4]) {
        self.draw_text(s, r, style, None, bgra, (false, true));
    }

    /// [`Painter::text`] for a text that changes from frame to frame, such as the size
    /// label's or the lens's "x, y": its layout is kept apart, among a few, so the values a
    /// drag passes through never push out the layouts of the labels around it.
    pub(crate) fn text_passing(&mut self, s: &str, r: RectF, style: &TextStyle, bgra: [u8; 4]) {
        self.draw_text(s, r, style, None, bgra, (true, false));
    }

    /// Draws `s` laid out in `r`: on one line (`fit` `None`) or as [`Painter::text_lines`];
    /// its layout kept as [`Painter::text_passing`]'s when `passing`, its digits tabular
    /// when `tabular`.
    fn draw_text(
        &mut self,
        s: &str,
        r: RectF,
        style: &TextStyle,
        fit: Option<Fit>,
        bgra: [u8; 4],
        (passing, tabular): (bool, bool),
    ) {
        // Glyphs may reach a little past their box (overhangs, accents).
        if !self.visible(r.grow(style.size)) {
            return;
        }
        let size = (r.right - r.left, r.bottom - r.top);
        let Some(layout) = self.layout_of(s, style, fit, size, (passing, tabular)) else {
            return;
        };
        self.paint_layout(&layout, r.left, r.top, bgra);
    }

    fn paint_layout(&mut self, layout: &IDWriteTextLayout, x: f32, y: f32, bgra: [u8; 4]) {
        self.set_color(bgra);
        let res = &self.target.res;
        // SAFETY: `layout` outlives the call; drawing between BeginDraw and EndDraw.
        unsafe {
            res.ctx
                .DrawTextLayout(vec2!(x, y), layout, &res.brush, D2D1_DRAW_TEXT_OPTIONS_NONE)
        };
    }

    /// The layout [`Painter::text`] draws `s` with in `style`, in a box of `max_w` by
    /// `max_h` pixels. Kept by the target while it is used, so asking again for the same
    /// costs no new layout. `None` when it cannot be made (reported by
    /// [`Painter::finish`]).
    #[cfg(test)]
    pub(crate) fn text_layout(
        &mut self,
        s: &str,
        style: &TextStyle,
        max_w: f32,
        max_h: f32,
    ) -> Option<IDWriteTextLayout> {
        self.layout_of(s, style, None, (max_w, max_h), (false, false))
    }

    fn layout_of(
        &mut self,
        s: &str,
        style: &TextStyle,
        fit: Option<Fit>,
        (max_w, max_h): (f32, f32),
        (passing, tabular): (bool, bool),
    ) -> Option<IDWriteTextLayout> {
        let size = (max_w.max(0.0), max_h.max(0.0));
        let made = self
            .target
            .res
            .formats
            .layout(s, style, fit, size, passing, tabular);
        match made {
            Ok(layout) => Some(layout),
            Err(e) => {
                self.fail(e);
                None
            }
        }
    }

    /// Draws `s` in `r` in at most `max_lines` lines, each `r`'s height divided by
    /// `max_lines`, wrapped at word breaks and ending with "…" where it does not fit,
    /// placed by `style.align`. One line is centred vertically, as in [`Painter::text`];
    /// more are top aligned. `max_lines` 0 counts as 1.
    pub fn text_lines(
        &mut self,
        s: &str,
        r: RectF,
        style: &TextStyle,
        bgra: [u8; 4],
        max_lines: u8,
    ) {
        let lines = max_lines.max(1);
        let line_height = (r.bottom - r.top) / f32::from(lines);
        self.draw_text(
            s,
            r,
            style,
            Some((lines, line_height.to_bits())),
            bgra,
            (false, false),
        );
    }

    /// Paints with `f`, keeping only what falls inside `r` (pixel-aligned, no smoothing).
    pub fn clip(&mut self, r: RectF, f: impl FnOnce(&mut Painter<'a>)) {
        let (on_target, outer) = (self.to_target(r), self.seen());
        self.clips.push(RectF {
            left: on_target.left.max(outer.left),
            top: on_target.top.max(outer.top),
            right: on_target.right.min(outer.right),
            bottom: on_target.bottom.min(outer.bottom),
        });
        // SAFETY: pushed and popped around `f`, between BeginDraw and EndDraw.
        unsafe {
            self.target
                .res
                .ctx
                .PushAxisAlignedClip(&rect(r), D2D1_ANTIALIAS_MODE_ALIASED)
        };
        f(self);
        // SAFETY: pops the clip pushed above; `f` cannot leave pushes of its own open.
        unsafe { self.target.res.ctx.PopAxisAlignedClip() };
        self.clips.pop();
    }

    /// `r`, given in the painter's coordinates now, in target pixels. Painters only move
    /// and scale here (a turn, [`Painter::rotated`], never reaches this), so it stays a
    /// rectangle.
    #[inline]
    fn to_target(&self, r: RectF) -> RectF {
        let t = self.transform;
        let (x0, x1) = (r.left * t[0] + t[4], r.right * t[0] + t[4]);
        let (y0, y1) = (r.top * t[3] + t[5], r.bottom * t[3] + t[5]);
        RectF {
            left: x0.min(x1),
            top: y0.min(y1),
            right: x0.max(x1),
            bottom: y0.max(y1),
        }
    }

    /// Whether painting inside `r` (in the painter's coordinates) can show: false when it
    /// lies wholly outside the clip of [`Painter::clip`], so it can be skipped.
    pub(crate) fn visible(&self, r: RectF) -> bool {
        let Some(c) = self.clips.last() else {
            return true;
        };
        let t = self.to_target(r);
        t.left < c.right && t.right > c.left && t.top < c.bottom && t.bottom > c.top
    }

    /// The geometry of `key`, kept by the target: made by `make` the first time, the same
    /// object while it is used. `None` when it cannot be made (reported by
    /// [`Painter::finish`]).
    pub(crate) fn geometry(
        &mut self,
        key: GeometryKey,
        make: impl FnOnce(&ID2D1Factory1) -> windows::core::Result<ID2D1Geometry>,
    ) -> Option<ID2D1Geometry> {
        let res = &mut self.target.res;
        match res.formats.geometry(&res.factory, key, make) {
            Ok(g) => Some(g),
            Err(e) => {
                self.fail(e);
                None
            }
        }
    }

    /// Fills `geometry` (in the painter's coordinates) with `bgra`.
    pub(crate) fn fill_geometry(&mut self, geometry: &ID2D1Geometry, bgra: [u8; 4]) {
        self.set_color(bgra);
        let res = &self.target.res;
        // SAFETY: drawing a geometry of this factory between BeginDraw and EndDraw.
        unsafe {
            res.ctx
                .FillGeometry(geometry, &res.brush, None::<&ID2D1Brush>)
        };
    }

    /// Reuse the corner preview's fade and button layers for these frames.
    /// Automatic layers can outlive the card and the device's idle trim.
    /// Leave the thumbnail's own clip unchanged at all display scales.
    pub fn use_preview_layers(&mut self) {
        self.preview = true;
    }

    fn temporary_layer(&self) -> Option<ID2D1Layer> {
        // SAFETY: the live drawing context makes the layer, held through
        // PopLayer. None requests the normal automatic layer on failure.
        unsafe { self.target.res.ctx.CreateLayer(None) }.ok()
    }

    /// Paints with `f`, then blends the result over what was there with `opacity`
    /// (0.0 to 1.0).
    pub fn opacity(&mut self, opacity: f32, f: impl FnOnce(&mut Painter<'a>)) {
        let everywhere = RectF {
            left: f32::MIN,
            top: f32::MIN,
            right: f32::MAX,
            bottom: f32::MAX,
        };
        self.opacity_within(everywhere, opacity, f);
    }

    /// [`Painter::opacity`] for painting that stays within `bounds` (in the painter's
    /// coordinates): the layer is made no larger. A layer as large as the part painted
    /// (a selection's whole edge, at the start of a resize) cost Direct2D about a
    /// millisecond to make, against nothing for one of a bar's size (2026-11-29).
    pub fn opacity_within(
        &mut self,
        bounds: RectF,
        opacity: f32,
        f: impl FnOnce(&mut Painter<'a>),
    ) {
        let mut params = D2D1_LAYER_PARAMETERS1 {
            contentBounds: rect(bounds),
            geometricMask: ManuallyDrop::new(None),
            maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            maskTransform: Default::default(),
            opacity: opacity.clamp(0.0, 1.0),
            opacityBrush: ManuallyDrop::new(None),
            layerOptions: D2D1_LAYER_OPTIONS1_NONE,
        };
        params.maskTransform.M11 = 1.0;
        params.maskTransform.M22 = 1.0;
        let layer = if self.preview {
            self.target
                .res
                .preview
                .fade
                .take()
                .or_else(|| self.temporary_layer())
        } else {
            None
        };
        // SAFETY: pushed and popped around `f`. The parameters hold no interfaces.
        unsafe { self.target.res.ctx.PushLayer(&params, layer.as_ref()) };
        self.layers += 1;
        f(self);
        self.layers -= 1;
        // SAFETY: pops the layer pushed above.
        unsafe { self.target.res.ctx.PopLayer() };
        if self.preview {
            self.target.res.preview.fade = layer;
        }
    }

    /// The pixels painting can show now, in the painter's coordinates: the clip of
    /// [`Painter::clip`], or else the whole target, rounded outwards. `None` when empty.
    pub(crate) fn area_shown(&self) -> Option<Rect> {
        let t = self.seen();
        let m = self.transform;
        if m[0].abs() < f32::EPSILON || m[3].abs() < f32::EPSILON {
            return None;
        }
        // Painters only move and scale, so the inverse is per axis.
        let (x0, x1) = ((t.left - m[4]) / m[0], (t.right - m[4]) / m[0]);
        let (y0, y1) = ((t.top - m[5]) / m[3], (t.bottom - m[5]) / m[3]);
        let r = Rect {
            left: x0.min(x1).floor() as i32,
            top: y0.min(y1).floor() as i32,
            right: x0.max(x1).ceil() as i32,
            bottom: y0.max(y1).ceil() as i32,
        };
        (r.right > r.left && r.bottom > r.top).then_some(r)
    }
}

impl Drop for Painter<'_> {
    fn drop(&mut self) {
        if let Err(e) = self.end() {
            self.target.pending = Some(e);
        }
    }
}

/// Rounded clipping and text measuring, for the corner card and its kin.
impl<'a> Painter<'a> {
    /// Paints with `f`, keeping only what falls inside `r` with its corners rounded to
    /// `radius`, with smooth edges. Should the clip shape fail, `f` paints unclipped and
    /// [`Painter::finish`] reports it.
    pub fn clip_round_rect(&mut self, r: RectF, radius: f32, f: impl FnOnce(&mut Painter<'a>)) {
        self.clip_round_rect_alpha(r, radius, 1.0, f);
    }

    /// Paints with `f`, clipped to `r` with corners rounded to `radius` and composited at
    /// `opacity` (`0.0..=1.0`) in a single Direct2D layer. The mask geometry is cached by
    /// size and corner radius `(w, h, radius)` and translated via `maskTransform`, so moving
    /// panels (such as the Ctrl-lens during drags) reuse one geometry without rebuilding it.
    pub fn clip_round_rect_alpha(
        &mut self,
        r: RectF,
        radius: f32,
        opacity: f32,
        f: impl FnOnce(&mut Painter<'a>),
    ) {
        self.clip_round_rect_on(r, radius, opacity, None, f);
    }

    pub(crate) fn clip_button(&mut self, r: RectF, radius: f32, f: impl FnOnce(&mut Painter<'a>)) {
        if !self.preview {
            return self.clip_round_rect(r, radius, f);
        }
        let layer = self
            .target
            .res
            .preview
            .border
            .take()
            .or_else(|| self.temporary_layer());
        self.clip_round_rect_on(r, radius, 1.0, layer.as_ref(), f);
        self.target.res.preview.border = layer;
    }

    fn clip_round_rect_on(
        &mut self,
        r: RectF,
        radius: f32,
        opacity: f32,
        layer: Option<&ID2D1Layer>,
        f: impl FnOnce(&mut Painter<'a>),
    ) {
        let w = (r.right - r.left).max(0.0);
        let h = (r.bottom - r.top).max(0.0);
        let key = [
            CLIP_RR_GEOMETRY,
            w.to_bits(),
            h.to_bits(),
            radius.to_bits(),
            0,
            0,
            0,
            0,
        ];
        let local = RectF {
            left: 0.0,
            top: 0.0,
            right: w,
            bottom: h,
        };
        let Some(shape) = self.geometry(key, |factory| {
            // SAFETY: a plain value into a live factory.
            unsafe { factory.CreateRoundedRectangleGeometry(&rounded(local, radius)) }
                .map(Into::into)
        }) else {
            f(self);
            return;
        };
        self.clip_geometry(r, shape, (r.left, r.top), opacity, layer, f);
    }

    fn clip_geometry(
        &mut self,
        r: RectF,
        shape: ID2D1Geometry,
        offset: (f32, f32),
        opacity: f32,
        layer: Option<&ID2D1Layer>,
        f: impl FnOnce(&mut Painter<'a>),
    ) {
        let mut params = D2D1_LAYER_PARAMETERS1 {
            contentBounds: rect(r),
            geometricMask: ManuallyDrop::new(Some(shape)),
            maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            maskTransform: Default::default(),
            opacity: opacity.clamp(0.0, 1.0),
            opacityBrush: ManuallyDrop::new(None),
            layerOptions: D2D1_LAYER_OPTIONS1_NONE,
        };
        params.maskTransform.M11 = 1.0;
        params.maskTransform.M22 = 1.0;
        params.maskTransform.M31 = offset.0;
        params.maskTransform.M32 = offset.1;
        // SAFETY: pushed and popped around `f`; the layer keeps its own reference to the
        // shape while it is pushed.
        unsafe { self.target.res.ctx.PushLayer(&params, layer) };
        self.layers += 1;
        f(self);
        self.layers -= 1;
        // SAFETY: pops the layer pushed above.
        unsafe { self.target.res.ctx.PopLayer() };
        // The shape was only lent to the parameters; this releases it.
        drop(ManuallyDrop::into_inner(params.geometricMask));
    }

    /// Paints with `f`, keeping only the pixels whose centres lie inside the polygon
    /// through `points` (closed, even-odd, hard edges): the pixels a Freeform selection's
    /// mask keeps. Fewer than three points: `f` paints unclipped. Should the shape fail, `f`
    /// paints unclipped and [`Painter::finish`] reports it.
    pub fn clip_polygon(&mut self, points: &[PointF], f: impl FnOnce(&mut Painter<'a>)) {
        self.clip_polygon_on(points, None, f);
    }

    /// A pin's badge is drawn only once. Letting Direct2D cache its temporary
    /// layer costs another 2 MiB after each pin and idle trim on some drivers.
    pub(crate) fn clip_badge(&mut self, points: &[PointF], f: impl FnOnce(&mut Painter<'a>)) {
        let layer = self.temporary_layer();
        self.clip_polygon_on(points, layer.as_ref(), f);
    }

    fn clip_polygon_on(
        &mut self,
        points: &[PointF],
        layer: Option<&ID2D1Layer>,
        f: impl FnOnce(&mut Painter<'a>),
    ) {
        let [first, rest @ ..] = points else {
            f(self);
            return;
        };
        if rest.len() < 2 {
            f(self);
            return;
        }
        let res = &self.target.res;
        // SAFETY: the geometry is closed before it is used; each stack chunk outlives the
        // `AddLines` call that reads it.
        let shape: windows::core::Result<ID2D1Geometry> = unsafe {
            res.factory.CreatePathGeometry().and_then(|geometry| {
                let sink = geometry.Open()?;
                sink.SetFillMode(D2D1_FILL_MODE_ALTERNATE);
                sink.BeginFigure(vec2!(first.x, first.y), D2D1_FIGURE_BEGIN_FILLED);
                add_lines_chunked(&sink, rest);
                sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                sink.Close()?;
                Ok(geometry.into())
            })
        };
        let shape = match shape {
            Ok(s) => s,
            Err(e) => {
                self.fail(win("render: clip_polygon")(e));
                f(self);
                return;
            }
        };
        let everywhere = RectF {
            left: f32::MIN,
            top: f32::MIN,
            right: f32::MAX,
            bottom: f32::MAX,
        };
        let mut params = D2D1_LAYER_PARAMETERS1 {
            contentBounds: rect(everywhere),
            geometricMask: ManuallyDrop::new(Some(shape)),
            maskAntialiasMode: D2D1_ANTIALIAS_MODE_ALIASED,
            maskTransform: Default::default(),
            opacity: 1.0,
            opacityBrush: ManuallyDrop::new(None),
            layerOptions: D2D1_LAYER_OPTIONS1_NONE,
        };
        params.maskTransform.M11 = 1.0;
        params.maskTransform.M22 = 1.0;
        // SAFETY: pushed and popped around `f`; the layer keeps its own reference to the
        // shape while it is pushed.
        unsafe { self.target.res.ctx.PushLayer(&params, layer) };
        self.layers += 1;
        f(self);
        self.layers -= 1;
        // SAFETY: pops the layer pushed above.
        unsafe { self.target.res.ctx.PopLayer() };
        // The shape was only lent to the parameters; this releases it.
        drop(ManuallyDrop::into_inner(params.geometricMask));
    }

    /// The width in pixels that [`Painter::text`] gives `s` in `style`; 0 when it cannot be
    /// measured (reported by [`Painter::finish`]).
    pub fn text_width(&mut self, s: &str, style: &TextStyle) -> f32 {
        self.measure_width(s, style, false)
    }

    /// Measure a changing value in the same cache as [`Painter::text_passing`].
    pub(crate) fn passing_width(&mut self, s: &str, style: &TextStyle) -> f32 {
        self.measure_width(s, style, true)
    }

    /// Draws up to four single-line `runs` side by side, centred horizontally as one line
    /// inside `r` and vertically inside `r`'s height, with an optional hairline `divider`
    /// before one non-empty run.
    ///
    /// Each non-empty run's layout and advance come from the passing cache with
    /// `(f32::MAX, r.height())`, matching [`crate::Renderer::text_runs_advance`], so measuring
    /// a breadcrumb and painting it share one DirectWrite layout per run without evicting
    /// steady bar labels.
    pub(crate) fn text_runs(
        &mut self,
        runs: [TextRun<'_>; 4],
        r: RectF,
        divider: Option<RunDivider>,
    ) {
        // Glyphs may reach a little past their box (overhangs, accents).
        if !self.visible(r.grow(runs[0].style.size)) {
            return;
        }
        let max_h = (r.bottom - r.top).max(0.0);
        let mut laid: [Option<(IDWriteTextLayout, f32, [u8; 4])>; 4] = [None, None, None, None];
        let mut total = 0.0f32;
        let mut err = None;
        {
            let mut shared = self.target.res.formats.shared.borrow_mut();
            for (slot, run) in laid.iter_mut().zip(runs) {
                if run.text.is_empty() {
                    continue;
                }
                match shared.layout_with_advance(
                    run.text,
                    &run.style,
                    (f32::MAX, max_h),
                    true,
                    run.tabular,
                ) {
                    Ok((layout, w)) => {
                        total += w;
                        *slot = Some((layout, w, run.bgra));
                    }
                    Err(e) => {
                        err = Some(e);
                        break;
                    }
                }
            }
        }
        if let Some(e) = err {
            self.fail(e);
            return;
        }
        if let Some(div) = divider
            && laid.get(div.before).is_some_and(Option::is_some)
        {
            total += div.room;
        }
        let mut x = ((r.left + r.right - total) / 2.0).round();
        for (i, item) in laid.into_iter().enumerate() {
            let Some((layout, w, bgra)) = item else {
                continue;
            };
            if let Some(div) = divider
                && i == div.before
            {
                let mid = ((r.top + r.bottom) / 2.0).round();
                let top = (mid - div.height / 2.0).round();
                self.fill_rect(
                    RectF {
                        left: x + div.gap,
                        top,
                        right: x + div.gap + div.width,
                        bottom: top + div.height,
                    },
                    div.bgra,
                );
                x += div.room;
            }
            self.set_color(bgra);
            let res = &self.target.res;
            // SAFETY: `layout` outlives the call; drawing between BeginDraw and EndDraw.
            unsafe {
                res.ctx.DrawTextLayout(
                    vec2!(x, r.top),
                    &layout,
                    &res.brush,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                )
            };
            x += w;
        }
    }

    fn measure_width(&mut self, s: &str, style: &TextStyle, passing: bool) -> f32 {
        let measured = self.target.res.formats.shared.borrow_mut().text_metrics(
            s,
            style,
            (f32::MAX, f32::MAX),
            passing,
            false,
        );
        match measured {
            Ok((w, _)) => w,
            Err(e) => {
                self.fail(e);
                0.0
            }
        }
    }

    /// The advance in pixels of `s` in `style` on one line, trailing spaces included: where
    /// the next run of text starts. 0 when it cannot be measured (reported by
    /// [`Painter::finish`]).
    pub fn text_advance(&mut self, s: &str, style: &TextStyle) -> f32 {
        self.advance_of(s, style, false)
    }

    /// [`Painter::text_advance`] with its digits in tabular figures, as
    /// [`Painter::text_tabular`] draws them.
    pub fn text_advance_tabular(&mut self, s: &str, style: &TextStyle) -> f32 {
        self.advance_of(s, style, true)
    }

    fn advance_of(&mut self, s: &str, style: &TextStyle, tabular: bool) -> f32 {
        if s.is_empty() {
            return 0.0;
        }
        let measured = self.target.res.formats.shared.borrow_mut().text_metrics(
            s,
            style,
            (f32::MAX, f32::MAX),
            false,
            tabular,
        );
        match measured {
            Ok((_, adv)) => adv,
            Err(e) => {
                self.fail(e);
                0.0
            }
        }
    }

    /// How many lines [`Painter::text_lines`] wraps `s` in `style` onto at `max_w` pixels
    /// wide, at most `max_lines`; 1 when it cannot be measured (reported by
    /// [`Painter::finish`]).
    pub(crate) fn wrapped_lines(
        &mut self,
        s: &str,
        style: &TextStyle,
        max_w: f32,
        max_lines: u8,
    ) -> u8 {
        let lines = max_lines.max(1);
        // Lines as tall as the text, all of them inside the box.
        let line = style.size * 1.5;
        let fit = Some((lines, line.to_bits()));
        let box_size = (max_w, line * f32::from(lines));
        let Some(layout) = self.layout_of(s, style, fit, box_size, (false, false)) else {
            return 1;
        };
        let mut metrics = windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_METRICS::default();
        // SAFETY: `metrics` is a live local the call fills in.
        match unsafe { layout.GetMetrics(&mut metrics) } {
            Ok(()) => u8::try_from(metrics.lineCount)
                .unwrap_or(lines)
                .clamp(1, lines),
            Err(e) => {
                self.fail(win("render: wrapped_lines")(e));
                1
            }
        }
    }
}

// Acrylic panels and soft shadows. Declared after `vec2!`, which it uses.
mod acrylic;
mod caption;
pub(crate) use caption::Caption;
pub use caption::{
    CaptionCaret, CaptionHit, CaptionMove, caption_caret, caption_fonts, caption_hit, caption_move,
    caption_size,
};
mod glow;
mod ink;
mod obscure;
pub use obscure::SpotlightLayer;

pub use acrylic::Backdrop;
pub(crate) use acrylic::{Recipe, ShadowLayer, Under, clear_of_outline};
pub(crate) use ink::InkCache;
pub(crate) use obscure::{
    Averaged, Obscured, Scratch, cells_around, fits_one_bitmap, input_area, paint_obscured,
    paint_rect, pieces, pixel_rect,
};

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use snip_geometry::Size;
    use windows::core::Interface;

    use super::*;
    use crate::renderer::{Backend, Renderer};

    const STYLE: TextStyle = TextStyle {
        family: UI_FONT,
        size: 12.0,
        weight: 400,
        align: TextAlign::Center,
    };

    #[test]
    fn a_text_layout_is_made_once_and_kept_while_used() {
        let r = Renderer::new(Backend::Software).unwrap();
        let mut t = r.offscreen(Size { w: 8, h: 8 }).unwrap();
        let mut p = t.begin().unwrap();
        let raw = |p: &mut Painter<'_>, s: &str, w: f32| {
            p.text_layout(s, &STYLE, w, 20.0).unwrap().as_raw()
        };
        let copy = raw(&mut p, "Copy", 40.0);
        assert_eq!(raw(&mut p, "Copy", 40.0), copy);
        // Another box, another layout.
        assert_ne!(raw(&mut p, "Copy", 41.0), copy);
        // Many passing texts (a size label while dragging) push out the oldest, not one
        // used meanwhile.
        for i in 0..2 * LAYOUTS {
            raw(&mut p, &format!("{i} x {i}"), 40.0);
            if i % 8 == 0 {
                assert_eq!(raw(&mut p, "Copy", 40.0), copy);
            }
        }
        assert_eq!(raw(&mut p, "Copy", 40.0), copy);
        assert!(p.target.res.formats.shared.borrow().layouts.len() <= LAYOUTS);
        p.finish().unwrap();
    }

    #[test]
    fn texts_passing_by_never_push_out_the_kept_layouts() {
        let r = Renderer::new(Backend::Software).unwrap();
        let mut t = r.offscreen(Size { w: 8, h: 8 }).unwrap();
        let mut p = t.begin().unwrap();
        let copy = p.text_layout("Copy", &STYLE, 40.0, 20.0).unwrap().as_raw();
        // A drag's size label and "x, y", a new value each frame, the bar not painted.
        let r = RectF {
            left: 0.0,
            top: 0.0,
            right: 8.0,
            bottom: 8.0,
        };
        for i in 0..2 * LAYOUTS {
            p.text_passing(&format!("{i} x {i}"), r, &STYLE, [0xff; 4]);
            p.text_passing(&format!("{i}, {i}"), r, &STYLE, [0xff; 4]);
        }
        {
            let shared = p.target.res.formats.shared.borrow();
            assert_eq!(shared.passing.len(), PASSING);
            assert_eq!(shared.layouts.len(), 1);
        }
        assert_eq!(
            p.text_layout("Copy", &STYLE, 40.0, 20.0).unwrap().as_raw(),
            copy
        );
        p.finish().unwrap();
    }

    /// The colour picker's values change with each pixel the pointer crosses: the bar's
    /// live value and the magnifier's HEX are laid out among the passing texts, so a pass
    /// over a picture does not push the bars' labels out of the layouts kept.
    #[test]
    fn the_colour_pickers_values_pass_by_the_kept_layouts() {
        use snip_geometry::{Bitmap, Monitor, MonitorId, Point};

        use crate::controls::{
            ColorFormat, ControlId, MAGNIFIER_CELLS, color_picker_bar, magnifier, paint_bar,
            paint_magnifier,
        };

        let r = Renderer::new(Backend::Software).unwrap();
        let mut t = r.offscreen(Size { w: 800, h: 400 }).unwrap();
        let bounds = Rect {
            left: 0,
            top: 0,
            right: 800,
            bottom: 400,
        };
        let monitor = Monitor {
            id: MonitorId(1),
            bounds,
            scale_percent: 100,
            hdr: false,
        };
        let backdrop = Backdrop::new(0.0);
        let m = magnifier(Point { x: 100, y: 200 }, bounds, 100);
        let side = MAGNIFIER_CELLS;
        let mut source = Bitmap::new(Size { w: side, h: side });
        let mut p = t.begin().unwrap();
        let mut pass = |p: &mut Painter<'_>, i: u8| {
            let ink = [i, 255 - i, i / 2, 0xff];
            let mut bar = color_picker_bar(&monitor, [0; 4], ColorFormat::Hex, true);
            for (id, value) in &mut bar.ink {
                if *id == ControlId::HexValue {
                    *value = ink;
                }
            }
            paint_bar(p, &bar, true, [0xd4, 0x78, 0x00, 0xff], None);
            for px in source.bgra.as_chunks_mut::<4>().0 {
                *px = ink;
            }
            paint_magnifier(p, &m, &source, true, &backdrop);
        };
        pass(&mut p, 0);
        let kept = p.target.res.formats.shared.borrow().layouts.len();
        for i in 1..=200 {
            pass(&mut p, i);
        }
        assert_eq!(p.target.res.formats.shared.borrow().layouts.len(), kept);
        p.finish().unwrap();
    }

    #[test]
    fn scrubbing_trim_keeps_the_labels_and_fits_one_frame_of_readouts() {
        use crate::controls::{
            ClipBarState, ClipLook, ControlState, Motion, TimelineView, clip_bar, format_exact,
            paint_clip_bar, paint_timeline_bar, timeline_bar,
        };
        let r = Renderer::new(Backend::Software).unwrap();
        let mut t = r.offscreen(Size { w: 800, h: 220 }).unwrap();
        let mut p = t.begin().unwrap();
        let look = ClipLook {
            dark: true,
            accent: [0xff; 4],
            focus: None,
            motion: &Motion::SETTLED,
            backdrop: &Backdrop::new(0.0),
            behind: None,
        };
        let paint = |p: &mut Painter<'_>, i: u64| {
            let state = ClipBarState {
                playing: false,
                muted: false,
                volume: 1.0,
                position_ms: i * 17,
                duration_ms: 10_000,
                trimming: true,
                busy: None,
                kept_ms: 10_000 - i * 17,
                kept_frames: 600 - i,
                temporary: false,
            };
            let area = Rect {
                left: 16,
                top: 150,
                right: 784,
                bottom: 200,
            };
            let bar = clip_bar(area, 100, &state);
            paint_clip_bar(p, &bar, &state, &look);
            let strip = timeline_bar(area.translate(0, -70), 600, i, Some((i, 599)));
            paint_timeline_bar(
                p,
                &strip,
                &TimelineView {
                    dark: true,
                    accent: look.accent,
                    scale_percent: 100,
                    hovered: false,
                    thumb: ControlState::Normal,
                    focus: None,
                    frames: &[],
                    frames_opacity: 1.0,
                    readouts: Some([
                        (&format_exact(i * 17), &format!("frame {i}")),
                        ("0:09.983", "frame 599"),
                    ]),
                },
            );
        };
        paint(&mut p, 0);
        let shared = p.target.res.formats.shared.clone();
        let kept = shared.borrow().layouts.len();
        for i in 1..40 {
            paint(&mut p, i);
        }
        assert_eq!(shared.borrow().layouts.len(), kept);
        let layouts = || {
            shared
                .borrow()
                .passing
                .iter()
                .map(|e| e.layout.clone())
                .collect::<Vec<_>>()
        };
        let before = layouts();
        paint(&mut p, 39);
        assert_eq!(layouts(), before);
        p.finish().unwrap();
    }

    /// Tabular figures make every digit as wide as "0" (Segoe UI Variable's "1" is
    /// narrower by default), so "111%" and "100%" lay out equally wide.
    #[test]
    fn tabular_digits_are_all_as_wide_as_zero() {
        let r = Renderer::new(Backend::Software).unwrap();
        let mut t = r.offscreen(Size { w: 8, h: 8 }).unwrap();
        let mut p = t.begin().unwrap();
        let mut width = |s: &str, tabular: bool| {
            let layout = p
                .layout_of(s, &STYLE, None, (400.0, 40.0), (false, tabular))
                .unwrap();
            let mut m = windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_METRICS::default();
            // SAFETY: `m` is a live local the call fills in.
            unsafe { layout.GetMetrics(&mut m) }.unwrap();
            m.widthIncludingTrailingWhitespace
        };
        assert!(width("111%", false) < width("100%", false));
        assert_eq!(width("111%", true), width("100%", true));
        p.finish().unwrap();
    }

    #[test]
    fn text_layouts_are_shared_across_targets_of_one_renderer() {
        let r = Renderer::new(Backend::Software).unwrap();
        let mut warm = r.offscreen(Size { w: 8, h: 8 }).unwrap();
        let first = {
            let mut p = warm.begin().unwrap();
            let raw = p
                .text_layout("Shared", &STYLE, 60.0, 20.0)
                .unwrap()
                .as_raw();
            p.finish().unwrap();
            raw
        };
        drop(warm);
        let mut real = r.offscreen(Size { w: 8, h: 8 }).unwrap();
        let mut p = real.begin().unwrap();
        let second = p
            .text_layout("Shared", &STYLE, 60.0, 20.0)
            .unwrap()
            .as_raw();
        p.finish().unwrap();
        assert_eq!(first, second);
    }

    #[test]
    fn a_geometry_is_made_once_per_key() {
        let r = Renderer::new(Backend::Software).unwrap();
        let mut t = r.offscreen(Size { w: 8, h: 8 }).unwrap();
        let mut p = t.begin().unwrap();
        let mut made = 0;
        let mut get = |p: &mut Painter<'_>, k: u32| {
            p.geometry([k; 8], |f| {
                made += 1;
                // SAFETY: a plain value into a live factory.
                unsafe { f.CreateRectangleGeometry(&rect(RectF::default())) }?.cast()
            })
            .unwrap()
            .as_raw()
        };
        let a = get(&mut p, 1);
        assert_eq!(get(&mut p, 1), a);
        assert_ne!(get(&mut p, 2), a);
        drop(get);
        assert_eq!(made, 2);
        p.finish().unwrap();
    }

    #[test]
    fn preview_layers_survive_a_fade_and_release_at_trim() {
        let r = Renderer::new(Backend::Software).unwrap();
        let size = Size { w: 360, h: 316 };
        let mut automatic = r.offscreen(size).unwrap();
        let mut preview = r.offscreen(size).unwrap();
        let border = RectF {
            left: 19.0,
            top: 191.0,
            right: 193.0,
            bottom: 235.0,
        };
        let mut layers = None;
        for (dy, opacity) in [(-7.75, 0.13), (3.0, 0.71), (0.0, 1.0)] {
            for (target, keep) in [(&mut automatic, false), (&mut preview, true)] {
                let mut p = target.begin().unwrap();
                if keep {
                    p.use_preview_layers();
                }
                p.clear([18, 30, 60, 170]);
                p.opacity(opacity, |p| {
                    p.translate(0.0, dy, |p| {
                        p.clip_button(border, 6.0, |p| {
                            p.fill_rect(
                                RectF {
                                    top: border.bottom - 1.0,
                                    ..border
                                },
                                [19, 53, 87, 255],
                            );
                        });
                    });
                });
                p.finish().unwrap();
            }
            assert!(automatic.read_back().unwrap() == preview.read_back().unwrap());
            assert!(automatic.res.preview.fade.is_none() && automatic.res.preview.border.is_none());
            let cached = &preview.res.preview;
            let ids = (
                cached.fade.as_ref().unwrap().as_raw(),
                cached.border.as_ref().unwrap().as_raw(),
            );
            assert_ne!(ids.0, ids.1);
            assert_eq!(ids, *layers.get_or_insert(ids));
            r.trim_idle(0, true);
        }
        preview.trim();
        assert!(preview.res.preview.fade.is_none() && preview.res.preview.border.is_none());
    }

    #[test]
    fn clip_round_rect_reuses_one_geometry_across_positions() {
        let r = Renderer::new(Backend::Software).unwrap();
        let mut t = r.offscreen(Size { w: 128, h: 128 }).unwrap();
        let mut p = t.begin().unwrap();
        for i in 0..8 {
            let off = (i * 5) as f32;
            let box_r = RectF {
                left: off,
                top: off,
                right: off + 40.0,
                bottom: off + 40.0,
            };
            p.clip_round_rect(box_r, 8.0, |p| {
                p.fill_rect(box_r, [0xff, 0x80, 0x40, 0xff]);
            });
        }
        assert_eq!(p.target.res.formats.shared.borrow().geometries.len(), 1);
        p.finish().unwrap();
    }

    #[test]
    fn fill_round_band_reuses_one_geometry_across_positions() {
        let r = Renderer::new(Backend::Software).unwrap();
        let mut t = r.offscreen(Size { w: 256, h: 128 }).unwrap();
        let mut p = t.begin().unwrap();
        for i in 0..8 {
            let x = (i * 11) as f32;
            let pill = RectF {
                left: x,
                top: 12.0,
                right: x + 36.0,
                bottom: 44.0,
            };
            p.fill_round_band(pill, 4.0, 1.0, [0xff, 0xff, 0xff, 0x17]);
        }
        assert_eq!(p.target.res.formats.shared.borrow().geometries.len(), 1);
        p.finish().unwrap();
    }

    #[test]
    fn fill_rect_gradient_caches_brushes_across_positions() {
        let r = Renderer::new(Backend::Software).unwrap();
        let mut t = r.offscreen(Size { w: 256, h: 128 }).unwrap();
        let mut p = t.begin().unwrap();
        let stops = [
            (0.0, [0xd4, 0x78, 0x00, 0xc0]),
            (0.5, [0xd4, 0x78, 0x00, 0x60]),
            (1.0, [0xd4, 0x78, 0x00, 0x00]),
        ];
        for i in 0..8 {
            let x = (i * 16) as f32;
            let box_r = RectF {
                left: x,
                top: 10.0,
                right: x + 12.0,
                bottom: 90.0,
            };
            p.fill_rect_gradient(box_r, PointF { x, y: 10.0 }, PointF { x, y: 90.0 }, &stops);
        }
        assert_eq!(p.target.res.formats.linear_grads.len(), 1);
        p.finish().unwrap();
    }

    #[test]
    fn vignette_fade_reuses_one_cached_brush() {
        let r = Renderer::new(Backend::Software).unwrap();
        let mut t = r.offscreen(Size { w: 128, h: 128 }).unwrap();
        let mut p = t.begin().unwrap();
        let monitor = RectF {
            left: 0.0,
            top: 0.0,
            right: 128.0,
            bottom: 128.0,
        };
        let full_c = crate::backdrop::DIM_DARK_CENTER;
        let full_e = crate::backdrop::dim_edge(full_c);
        // Fade up from 5% to 100%, then back down to 5%: all steps share one cached slot.
        for step in (1..=20).chain((1..20).rev()) {
            let k = step as f32 / 20.0;
            p.fill_vignette_rect(monitor, monitor, full_c * k, full_e * k);
        }
        assert_eq!(p.target.res.formats.vignettes.len(), 1);
        p.finish().unwrap();
    }

    #[test]
    fn tabular_layout_caches_one_typography_object() {
        let r = Renderer::new(Backend::Software).unwrap();
        let t = r.offscreen(Size { w: 128, h: 64 }).unwrap();
        let style = TextStyle {
            family: UI_FONT,
            size: 14.0,
            weight: 600,
            align: TextAlign::Start,
        };
        let mut formats = t.res.formats.shared.borrow_mut();
        assert!(formats.tabular_typography.is_none());
        let l1 = formats
            .layout_in("00:01", &style, None, (128.0, 64.0), true, true)
            .unwrap();
        let first_ptr = formats.tabular_typography.clone().unwrap();
        let l2 = formats
            .layout_in("00:02", &style, None, (128.0, 64.0), true, true)
            .unwrap();
        assert_eq!(formats.tabular_typography.as_ref(), Some(&first_ptr));
        // Both layouts carry the tabular figures typography.
        let mut got1 = None;
        let mut got2 = None;
        // SAFETY: live layouts; out-pointers are valid locals.
        unsafe {
            l1.GetTypography(0, &mut got1, None).unwrap();
            l2.GetTypography(0, &mut got2, None).unwrap();
        }
        assert_eq!(got1.as_ref(), Some(&first_ptr));
        assert_eq!(got2.as_ref(), Some(&first_ptr));
    }
}
