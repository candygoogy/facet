//! One transient DirectWrite layout for shaping, line breaks, hits and export.
//! User text must never enter the interface's string caches.
use super::*;
use snip_draw::{LetterStyle, TextBox};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FONT_STYLE_ITALIC, DWRITE_HIT_TEST_METRICS, DWRITE_LINE_METRICS, DWRITE_TEXT_METRICS,
};

/// Installed font families, collected once when the font list first opens.
/// The document refers to these names for the rest of the process.
pub fn caption_fonts() -> &'static [String] {
    static FAMILIES: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    FAMILIES.get_or_init(|| {
        let mut names = with_measuring(|cache| {
            let mut family_list = None;
            let mut names = Vec::new();
            // SAFETY: the collection and each names interface stay alive through
            // their queries. GetString receives room for its terminating zero.
            unsafe {
                cache
                    .dwrite
                    .GetSystemFontCollection(&mut family_list, false)
                    .map_err(win("caption fonts"))?;
                if let Some(list) = family_list {
                    for i in 0..list.GetFontFamilyCount() {
                        let Ok(labels) = list.GetFontFamily(i).and_then(|f| f.GetFamilyNames())
                        else {
                            continue;
                        };
                        let (mut index, mut exists) = (0, BOOL::default());
                        if labels
                            .FindLocaleName(w!("en-us"), &mut index, &mut exists)
                            .is_err()
                            || !exists.as_bool()
                        {
                            index = 0;
                        }
                        let Ok(len) = labels.GetStringLength(index) else {
                            continue;
                        };
                        let mut buf = vec![0u16; len as usize + 1];
                        if len != 0 && labels.GetString(index, &mut buf).is_ok() {
                            names.push(String::from_utf16_lossy(&buf[..len as usize]));
                        }
                    }
                }
            }
            Ok(names)
        })
        .unwrap_or_default();
        if names.is_empty() {
            names.extend(snip_draw::CAPTION_FONTS.iter().map(|s| s.to_string()));
        }
        names.sort_by_cached_key(|s| s.to_lowercase());
        names.dedup();
        names
    })
}

fn units(s: &str) -> u32 {
    s.encode_utf16().count() as u32
}

fn byte(s: &str, pos: u32) -> usize {
    let mut n = 0;
    for (i, c) in s.char_indices() {
        n += c.len_utf16() as u32;
        if n > pos {
            return i;
        }
    }
    s.len()
}

pub(crate) struct Caption {
    layout: IDWriteTextLayout,
    runs: Vec<(DWRITE_TEXT_RANGE, LetterStyle)>,
}

mod locale;

impl Caption {
    fn new(formats: &mut SharedFormats, t: &TextBox, width: f32) -> Result<Self, WinError> {
        let (layout, total_units) = formats.caption_layout(t, width)?;
        locale::apply(&layout, &t.text)?;
        let mut runs = Vec::new();
        // SAFETY: all ranges count UTF-16 units of this layout's string. The
        // layout copies the font family, and never mutates the cached format.
        unsafe {
            if t.changes.is_empty() {
                if total_units > 0 {
                    let range = DWRITE_TEXT_RANGE {
                        startPosition: 0,
                        length: total_units,
                    };
                    if t.style.italic {
                        layout
                            .SetFontStyle(DWRITE_FONT_STYLE_ITALIC, range)
                            .map_err(win("caption italic"))?;
                    }
                    if t.style.underline {
                        layout
                            .SetUnderline(true, range)
                            .map_err(win("caption underline"))?;
                    }
                    if t.style.highlight.is_some() {
                        runs.push((range, t.style));
                    }
                }
            } else {
                runs.reserve(t.changes.len() + 1);
                let mut start = 0;
                for (bytes, style) in t.runs() {
                    let Some(content) = t.text.get(bytes) else {
                        continue;
                    };
                    if content.is_empty() {
                        continue;
                    }
                    let range = DWRITE_TEXT_RANGE {
                        startPosition: start,
                        length: units(content),
                    };
                    start += range.length;
                    if style.family != t.style.family {
                        layout
                            .SetFontFamilyName(&HSTRING::from(style.family), range)
                            .map_err(win("caption font"))?;
                    }
                    if style.size != t.style.size {
                        layout
                            .SetFontSize(f32::from(style.size), range)
                            .map_err(win("caption size"))?;
                    }
                    if style.bold != t.style.bold {
                        layout
                            .SetFontWeight(
                                DWRITE_FONT_WEIGHT(if style.bold { 700 } else { 400 }),
                                range,
                            )
                            .map_err(win("caption weight"))?;
                    }
                    if style.italic {
                        layout
                            .SetFontStyle(DWRITE_FONT_STYLE_ITALIC, range)
                            .map_err(win("caption italic"))?;
                    }
                    if style.underline {
                        layout
                            .SetUnderline(true, range)
                            .map_err(win("caption underline"))?;
                    }
                    runs.push((range, style));
                }
            }
        }
        Ok(Self { layout, runs })
    }

    fn rectangles(&self, range: DWRITE_TEXT_RANGE, at: PointF, mut paint: impl FnMut(RectF)) {
        if range.length == 0 {
            return;
        }
        let mut count = 0;
        // SAFETY: the first call asks for the buffer size. The second call
        // receives exactly that many writable records from this same layout.
        unsafe {
            let _ = self.layout.HitTestTextRange(
                range.startPosition,
                range.length,
                at.x,
                at.y,
                None,
                &mut count,
            );
            if count == 0 {
                return;
            }
            let mut hits = vec![DWRITE_HIT_TEST_METRICS::default(); count as usize];
            if self
                .layout
                .HitTestTextRange(
                    range.startPosition,
                    range.length,
                    at.x,
                    at.y,
                    Some(&mut hits),
                    &mut count,
                )
                .is_err()
            {
                return;
            }
            for m in hits.into_iter().take(count as usize) {
                paint(RectF {
                    left: m.left,
                    top: m.top,
                    right: m.left + m.width,
                    bottom: m.top + m.height,
                });
            }
        }
    }

    fn caret(&self, pos: u32, trailing: bool) -> Option<PointF> {
        let trailing = trailing && pos > 0;
        let pos = pos - u32::from(trailing);
        let (mut x, mut y, mut m) = (0., 0., DWRITE_HIT_TEST_METRICS::default());
        // SAFETY: all outputs are writable for the duration of this call.
        unsafe {
            self.layout
                .HitTestTextPosition(pos, trailing, &mut x, &mut y, &mut m)
                .ok()?;
        }
        Some(PointF { x, y })
    }

    fn caret_line(&self, t: &TextBox, pos: u32) -> Option<(PointF, PointF)> {
        let hit = self.caret(pos, t.caret_trailing)?;
        let em = t.em();
        let a = PointF {
            x: t.rect.left + hit.x,
            y: t.rect.top + hit.y + 0.2 * em,
        };
        Some((a, PointF { y: a.y + em, ..a }))
    }
}

/// Ends of the painted insertion point in picture pixels, for positioning IME UI.
pub fn caption_caret(t: &TextBox) -> Option<(PointF, PointF)> {
    let pos = units(t.text.get(..t.caret?)?);
    let c = with_measuring(|cache| Caption::new(cache, t, t.rect.right - t.rect.left))?;
    let (a, b) = c.caret_line(t, pos)?;
    let rotate = |p| snip_draw::rotate_about(p, t.frame().centre(), t.angle);
    Some((rotate(a), rotate(b)))
}

/// Natural size of a caption, wrapping at the available or manually set width.
pub fn caption_size(t: &TextBox, limit: f32) -> (f32, f32) {
    let width = t.wrap.unwrap_or(limit).min(limit).max(1.);
    let height = t.em() * 1.4;
    with_measuring(|cache| {
        let c = Caption::new(cache, t, width)?;
        let mut m = DWRITE_TEXT_METRICS::default();
        // SAFETY: the layout and output live through GetMetrics.
        unsafe { c.layout.GetMetrics(&mut m) }.map_err(win("caption metrics"))?;
        let w = if t.wrap.is_some() || m.lineCount as usize > t.text.split('\n').count() {
            width
        } else {
            (m.widthIncludingTrailingWhitespace.ceil().max(t.em()) + 4.).min(width)
        };
        Ok((w, m.height.max(height).ceil()))
    })
    .unwrap_or((width, height))
}

/// UTF-8 offsets for the glyph under the pointer and the nearest insertion point.
/// They differ on the trailing half of a glyph, including the last one in a word.
#[derive(Clone, Copy, Debug)]
pub struct CaptionHit {
    /// Start of the hit cluster, for word selection.
    pub character: usize,
    /// Closest edge of the hit cluster, for placing the caret.
    pub caret: usize,
}

impl Caption {
    fn hit(&self, text: &str, x: f32, y: f32) -> Result<CaptionHit, WinError> {
        let (mut trailing, mut inside, mut m) = (
            BOOL::default(),
            BOOL::default(),
            DWRITE_HIT_TEST_METRICS::default(),
        );
        // SAFETY: the metric and boolean outputs are live throughout the call.
        unsafe {
            self.layout
                .HitTestPoint(x, y, &mut trailing, &mut inside, &mut m)
        }
        .map_err(win("caption hit"))?;
        let character = byte(text, m.textPosition);
        let caret = if trailing.as_bool() {
            character + byte(&text[character..], m.length)
        } else {
            character
        };
        Ok(CaptionHit { character, caret })
    }
}

/// Hit a picture point in a rotated or wrapped text box.
pub fn caption_hit(t: &TextBox, p: PointF) -> CaptionHit {
    let p = t.local(p);
    with_measuring(|cache| {
        Caption::new(cache, t, t.rect.right - t.rect.left)?.hit(
            &t.text,
            p.x - t.rect.left,
            p.y - t.rect.top,
        )
    })
    .unwrap_or(CaptionHit {
        character: t.text.len(),
        caret: t.text.len(),
    })
}

/// Position of the insertion point in a shaped caption.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CaptionCaret {
    /// UTF-8 byte offset into the text.
    pub offset: usize,
    /// Use the previous cluster's end. At a wrap this is the preceding row.
    pub trailing: bool,
    /// Preferred horizontal position across consecutive Up and Down presses.
    column: Option<f32>,
}

impl CaptionCaret {
    /// Place the caret before the character at this byte offset.
    pub fn at(offset: usize) -> Self {
        Self {
            offset,
            ..Self::default()
        }
    }

    /// Place the caret after the character preceding this byte offset.
    pub fn after(offset: usize) -> Self {
        Self {
            trailing: offset > 0,
            ..Self::at(offset)
        }
    }
}

impl CaptionHit {
    /// Keep the side of the glyph that was actually clicked.
    pub fn position(self) -> CaptionCaret {
        if self.caret > self.character {
            CaptionCaret::after(self.caret)
        } else {
            CaptionCaret::at(self.caret)
        }
    }
}

/// Movement in visual lines, including soft wraps.
#[derive(Clone, Copy, Debug)]
pub enum CaptionMove {
    /// Start of the current row.
    Home,
    /// Last insertion point before the row breaks.
    End,
    /// Nearest column in the previous row.
    Up,
    /// Nearest column in the next row.
    Down,
}

/// Find the destination in one layout, independent of the picture's rotation.
pub fn caption_move(t: &TextBox, from: CaptionCaret, action: CaptionMove) -> CaptionCaret {
    let Some(before) = t.text.get(..from.offset) else {
        return from;
    };
    with_measuring(|cache| {
        let c = Caption::new(cache, t, t.rect.right - t.rect.left)?;
        let pos = units(before);
        let mut metrics = DWRITE_TEXT_METRICS::default();
        // SAFETY: the metrics and line buffer belong to this immutable layout.
        unsafe { c.layout.GetMetrics(&mut metrics) }.map_err(win("caption metrics"))?;
        match action {
            CaptionMove::Up | CaptionMove::Down => {
                let Some(at) = c.caret(pos, from.trailing) else {
                    return Ok(from);
                };
                let x = from.column.unwrap_or(at.x);
                let dy = if matches!(action, CaptionMove::Up) {
                    -0.5
                } else {
                    1.5
                };
                let y = at.y + dy * t.em() * 1.4;
                if y < 0. || y >= metrics.height {
                    return Ok(from);
                }
                let mut next = c.hit(&t.text, x, y)?.position();
                next.column = Some(x);
                Ok(next)
            }
            CaptionMove::Home | CaptionMove::End => {
                let mut count = 0;
                let mut rows = vec![DWRITE_LINE_METRICS::default(); metrics.lineCount as usize];
                // SAFETY: the slice has room for every row reported above.
                unsafe { c.layout.GetLineMetrics(Some(&mut rows), &mut count) }
                    .map_err(win("caption lines"))?;
                let mut start = 0;
                for line in rows.iter().take(count as usize) {
                    let end = start + line.length;
                    // A soft wrap has one byte offset and two valid caret positions.
                    let at_end = pos == end
                        && line.newlineLength == 0
                        && (from.trailing || from.offset == t.text.len());
                    if pos < end || at_end {
                        let head = byte(&t.text, start);
                        let tail = byte(&t.text, end - line.newlineLength);
                        return Ok(if matches!(action, CaptionMove::Home) || head == tail {
                            CaptionCaret::at(head)
                        } else {
                            CaptionCaret::after(tail)
                        });
                    }
                    start = end;
                }
                Ok(from)
            }
        }
    })
    .unwrap_or(from)
}

fn ink(s: LetterStyle) -> [u8; 4] {
    let c = s.color;
    [c.b, c.g, c.r, c.a]
}
fn outline(s: LetterStyle) -> [u8; 4] {
    let mut c = crate::text_on_accent(ink(s));
    c[3] = 190;
    c
}

impl Painter<'_> {
    /// Builds one transient layout for `t` on this target's shared DirectWrite factory, to
    /// reuse across painting and edit-overlay hit-testing within the same frame without
    /// entering any cache.
    pub(crate) fn make_caption(&mut self, t: &TextBox) -> Option<Caption> {
        let made = Caption::new(
            &mut self.target.res.formats.shared.borrow_mut(),
            t,
            t.rect.right - t.rect.left,
        );
        match made {
            Ok(c) => Some(c),
            Err(e) => {
                self.fail(e);
                None
            }
        }
    }

    pub(crate) fn caption_with(&mut self, t: &TextBox, prebuilt: Option<&Caption>) {
        if t.text.is_empty() {
            return;
        }
        let owned;
        let c = match prebuilt {
            Some(c) => c,
            None => match self.make_caption(t) {
                Some(c) => {
                    owned = c;
                    &owned
                }
                None => return,
            },
        };
        let origin = PointF {
            x: t.rect.left,
            y: t.rect.top,
        };
        let mut brushes = Vec::new();
        for &(range, style) in &c.runs {
            if let Some(bg) = style.highlight {
                c.rectangles(range, origin, |r| {
                    self.fill_rect(r, [bg.b, bg.g, bg.r, bg.a])
                });
            }
            if style.color == t.style.color {
                continue;
            }
            // SAFETY: the target owns the active context. DirectWrite retains
            // the brush for this layout only. Each is local to this paint.
            let effect = unsafe {
                self.target
                    .res
                    .ctx
                    .CreateSolidColorBrush(&color(ink(style)), None)
                    .and_then(|b| {
                        c.layout.SetDrawingEffect(&b, range)?;
                        Ok(b)
                    })
            };
            match effect {
                Ok(brush) => brushes.push((brush, style)),
                Err(e) => return self.fail(win("caption colour")(e)),
            }
        }
        if !t.plain {
            let d = (t.em() / 24.).clamp(0.75, 2.);
            for (brush, s) in &brushes {
                // SAFETY: each brush belongs to this context and is live.
                unsafe { brush.SetColor(&color(outline(*s))) }
            }
            for (x, y) in [(-d, 0.), (d, 0.), (0., -d), (0., d)] {
                self.paint_layout(&c.layout, origin.x + x, origin.y + y, outline(t.style));
            }
            for (brush, s) in &brushes {
                // SAFETY: restore the foreground for the final glyph pass.
                unsafe { brush.SetColor(&color(ink(*s))) }
            }
        }
        self.paint_layout(&c.layout, origin.x, origin.y, ink(t.style));
    }

    pub(crate) fn caption_edit_with(
        &mut self,
        t: &TextBox,
        offset: usize,
        scale: f32,
        accent: [u8; 4],
        prebuilt: Option<&Caption>,
    ) {
        let Some(before) = t.text.get(..offset) else {
            return;
        };
        let owned;
        let c = match prebuilt {
            Some(c) => c,
            None => {
                match with_measuring(|cache| Caption::new(cache, t, t.rect.right - t.rect.left)) {
                    Some(c) => {
                        owned = c;
                        &owned
                    }
                    None => return,
                }
            }
        };
        let pos = units(before);
        let em = t.em();
        if let Some(mark) = t
            .selection
            .and_then(|i| t.text.get(..i))
            .map(units)
            .filter(|m| *m != pos)
        {
            let range = DWRITE_TEXT_RANGE {
                startPosition: pos.min(mark),
                length: pos.abs_diff(mark),
            };
            c.rectangles(
                range,
                PointF {
                    x: t.rect.left,
                    y: t.rect.top,
                },
                |mut r| {
                    let inset = (em * 0.07).min((r.bottom - r.top) * 0.1);
                    r.top += inset;
                    r.bottom -= inset;
                    let radius = (2. * t.handle_scale).min((r.right - r.left) * 0.5);
                    self.fill_round_rect(r, radius, [accent[0], accent[1], accent[2], 96]);
                },
            );
        }
        if let Some((a, b)) = c.caret_line(t, pos) {
            let stroke = t.handle_scale.max(1. / scale);
            self.line(a, b, stroke + 2. / scale, [0, 0, 0, 215]);
            self.line(a, b, stroke, [255; 4]);
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::{Backend, Renderer};
    use snip_geometry::Size;

    #[test]
    fn ime_caption_fallback_matches_regional_reference_pixels() {
        let renderer = Renderer::new(Backend::Software).unwrap();
        let mut target = renderer.offscreen(Size { w: 600, h: 100 }).unwrap();
        let mut paint = |text: &str, locale: Option<windows::core::PCWSTR>| {
            let mut t = TextBox {
                text: text.into(),
                ..Default::default()
            };
            t.rect.right = 600.;
            t.rect.bottom = 100.;
            t.style.size = 50;
            let mut p = target.begin().unwrap();
            p.clear([0, 0, 0, 255]);
            let c = p.make_caption(&t).unwrap();
            if let Some(locale) = locale {
                // SAFETY: literal locale and the full UTF-16 range of this layout.
                unsafe {
                    c.layout.SetLocaleName(
                        locale,
                        DWRITE_TEXT_RANGE {
                            startPosition: 0,
                            length: units(text),
                        },
                    )
                }
                .unwrap();
            }
            p.caption_with(&t, Some(&c));
            p.finish().unwrap();
            target.read_back().unwrap().bgra
        };
        let diff = |a: &[u8], b: &[u8]| {
            a.as_chunks::<4>()
                .0
                .iter()
                .zip(b.as_chunks::<4>().0)
                .filter(|(a, b)| a != b)
                .count()
        };
        let mut wrong = 0;
        for (text, locale) in [
            ("简体中文骨直令返海", w!("zh-CN")),
            ("繁體中文骨直令返海", w!("zh-TW")),
            ("かな骨直令返海", w!("en-us")),
            ("한글骨直令返海", w!("en-us")),
            ("caption", w!("en-us")),
        ] {
            let actual = paint(text, None);
            let expected = paint(text, Some(locale));
            let japanese = paint(text, Some(w!("ja-JP")));
            eprintln!(
                "{text}: vs target {}, vs Japanese {}, between {}",
                diff(&actual, &expected),
                diff(&actual, &japanese),
                diff(&expected, &japanese)
            );
            wrong += diff(&actual, &expected);
        }
        assert_eq!(wrong, 0);
    }
}
