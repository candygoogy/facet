//! The chip under a QR code found in the picture: a glyph for
//! the code's kind, what the code says, its primary button (Open link, Send email, Call
//! phone number; none for plain text) and, after a divider, a copy button.
//!
//! Layout is pure: the label's width is estimated from its length, and the label is cut
//! with "…" where it does not fit.

use snip_geometry::{Point, Rect, RectF, dip_to_px};
use snip_text::{QrKind, qr_buttons};

use super::capture_bar::new_control;
use super::flyout::Behind;
use super::paint::{fade, glyph, mix, panel, theme};
use super::tooltip::{Tooltip, tooltip_below};
use super::{Control, ControlId, ControlState, CopyFade, paint_copy_glyph};
use crate::painter::{Backdrop, ICON_FONT, Painter, TextAlign, TextStyle, UI_FONT, Under};

// Sizes in DIPs, on the 4-DIP grid. TODO(F8 observe): Snipping Tool's QR chip.
/// The chip's height (the markup toolbar's) and its padding round the buttons: buttons are
/// 32 high, WinUI's standard button height.
const HEIGHT: f32 = 48.0;
const PAD: f32 = 8.0;
/// The kind's glyph: its inset from the chip's left edge, its box and the space after it.
const GLYPH_INSET: f32 = 12.0;
const GLYPH: f32 = 16.0;
const GLYPH_GAP: f32 = 8.0;
/// The label: its widest (what names where a button leads is never cut, a link's scheme and
/// host, an email's domain, a phone number: the chip grows for it), the least an email's part
/// before its domain keeps when it is cut, and the space before the buttons.
const LABEL_MAX: f32 = 240.0;
const LABEL_NAME_MIN: f32 = 48.0;
const LABEL_GAP: f32 = 12.0;
/// The primary button's padding each side (WinUI's ButtonPadding, 11 rounded to the grid).
const PRIMARY_PAD: f32 = 12.0;
/// The divider before Copy: the space on each side of it, and its width and height (the
/// toolbar's line between groups).
const DIVIDER_GAP: f32 = 4.0;
const DIVIDER_W: f32 = 1.0;
const DIVIDER_H: f32 = 24.0;
/// The copy button's side.
const COPY: f32 = 32.0;
/// Space between the code and the chip.
const OFFSET: f32 = 8.0;
/// Corner radius of the chip (OverlayCornerRadius) and of its buttons
/// (ControlCornerRadius).
const RADIUS: f32 = 8.0;
const BUTTON_RADIUS: f32 = 4.0;
/// Text size (BodyTextBlock) and icon size.
const TEXT: f32 = 14.0;
const ICON: f32 = 16.0;
/// How far text is raised from DirectWrite's vertical centre: WinUI's button padding is
/// one DIP less at the top than at the bottom, and DirectWrite centres Segoe UI's line box
/// a DIP low.
const TEXT_RAISE: f32 = 1.0;
/// Copy's glyph.
const COPY_GLYPH: char = '\u{E8C8}';

/// WinUI's AccentButton (microsoft-ui-xaml, `Common_themeresources_any.xaml`):
/// AccentFillColorSecondary and Tertiary are the accent at these opacities (hover,
/// pressed).
const ACCENT_HOVER: f32 = 0.9;
const ACCENT_PRESSED: f32 = 0.8;
/// ControlStrokeColorOnAccentDefault, the accent button's edge; ControlStrokeColorOnAccent
/// Secondary, its bottom line (AccentControlElevationBorderBrush), dark and light theme.
const ON_ACCENT_EDGE: [u8; 4] = [0xff, 0xff, 0xff, 0x14];
const ON_ACCENT_BOTTOM_DARK: [u8; 4] = [0x00, 0x00, 0x00, 0x23];
const ON_ACCENT_BOTTOM_LIGHT: [u8; 4] = [0x00, 0x00, 0x00, 0x66];

/// A QR code's chip, in physical pixels.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Chip {
    /// Its panel.
    pub rect: Rect,
    /// What the code says, on one line ([`snip_text::qr_label`]); a long email's part before
    /// its domain is cut.
    pub label: String,
    /// What kind of code it is: its glyph, and how the label is coloured.
    pub kind: QrKind,
    /// The button that hands the address to Windows, labelled with its action; `None` for
    /// copy-only text.
    pub primary: Option<Control>,
    /// The copy button: Copy's glyph, its label as the tooltip ([`chip_tooltip`]).
    pub copy: Control,
    /// The scale it was laid out at, in percent.
    pub scale_percent: u32,
}

impl Chip {
    /// The button under `p`, if any.
    pub fn hit(&self, p: Point) -> Option<ControlId> {
        self.primary
            .iter()
            .chain(std::iter::once(&self.copy))
            .find(|c| c.rect.contains(p))
            .map(|c| c.id)
    }

    fn px(&self, dip: f32) -> i32 {
        dip_to_px(dip, self.scale_percent)
    }

    /// Moves the chip and its buttons by `dx`, `dy`.
    fn translate(&mut self, dx: i32, dy: i32) {
        self.rect = self.rect.translate(dx, dy);
        for b in self
            .primary
            .iter_mut()
            .chain(std::iter::once(&mut self.copy))
        {
            b.rect = b.rect.translate(dx, dy);
        }
    }

    /// Positions all editor chips in code order. Returns the number placed before
    /// falling back to covering codes. All rectangles are in window pixels.
    pub fn place_in_editor(
        chips: &mut [Chip],
        codes: &[Rect],
        picture: Rect,
        canvas: Rect,
        notice: Option<Rect>,
        zoom: Option<Rect>,
        words: &[Rect],
    ) -> usize {
        let count = chips.len().min(codes.len());
        let chips = &mut chips[..count];
        let Some(first) = chips.first() else { return 0 };
        let gap = first.px(OFFSET);
        let edge = first.px(6.0);
        let bounds = Rect {
            left: canvas.left + edge,
            top: canvas.top + edge,
            right: canvas.right - edge,
            bottom: canvas.bottom - edge,
        };
        let h = high(first.rect);
        let obstacles = codes.iter().copied().chain(notice).chain(zoom);
        // Prefer the canvas outside the picture. Inside it, only use blank space.
        let aligned = (0..chips.len()).all(|i| {
            let code = codes[i];
            let (placed, rest) = chips.split_at_mut(i);
            let chip = &mut rest[0];
            let w = wide(chip.rect);
            if w > wide(bounds) {
                return false;
            }
            let x = ((code.left + code.right - w) / 2).clamp(bounds.left, bounds.right - w);
            for y in [picture.bottom + gap, code.bottom + gap, code.top - gap - h] {
                if y < bounds.top || y + h > bounds.bottom {
                    continue;
                }
                let panel = Rect {
                    left: x,
                    top: y,
                    right: x + w,
                    bottom: y + h,
                };
                if obstacles.clone().all(|r| clear(panel, r, gap))
                    && placed.iter().all(|c| clear(panel, c.rect, gap))
                    && (y >= picture.bottom || words.iter().all(|r| clear(panel, *r, gap)))
                {
                    chip.translate(x - chip.rect.left, y - chip.rect.top);
                    return true;
                }
            }
            false
        });
        if aligned {
            return chips.len();
        }

        // Group under the command row (or the note), centred in reading order. If a
        // code blocks a row, jump past its bottom in one step. At high zoom a side
        // margin may be the only available space.
        let top = notice.map_or(canvas.top, |r| r.bottom) + gap;
        let slot = |w: i32, top: i32, avoid: &[Rect]| {
            if w > wide(bounds) {
                return None;
            }
            let centre = (bounds.left + bounds.right - w) / 2;
            let start = Rect {
                left: centre,
                top,
                right: centre + w,
                bottom: top + h,
            };
            free_slot(
                start,
                bounds,
                gap,
                obstacles.clone().chain(avoid.iter().copied()),
            )
        };
        let width = chips.iter().map(|c| wide(c.rect) + gap).sum::<i32>() - gap;
        // A page full of text can leave no blank band. The grouped fallback can
        // cover words in that case, but never a code or another control.
        let group = |w, y| {
            slot(w, y, words).or_else(|| {
                if words.is_empty() {
                    None
                } else {
                    slot(w, y, &[])
                }
            })
        };
        if let Some((mut x, y)) = group(width, top) {
            for chip in chips.iter_mut() {
                chip.translate(x - chip.rect.left, y - chip.rect.top);
                x += wide(chip.rect) + gap;
            }
            return chips.len();
        }
        let mut next = top;
        let mut stacked = 0;
        for chip in chips.iter_mut() {
            let Some((x, y)) = group(wide(chip.rect), next) else {
                break;
            };
            chip.translate(x - chip.rect.left, y - chip.rect.top);
            next = y + h + gap;
            stacked += 1;
        }

        // Keep the part of the stack that fit. Start the rest at their original
        // per-code positions, giving up spacing before allowing controls to overlap.
        let visible = picture.intersect(&canvas).unwrap_or(canvas);
        for (i, &code) in codes[..count].iter().enumerate().skip(stacked) {
            let (placed, rest) = chips.split_at_mut(i);
            let chip = &mut rest[0];
            let start = chip_rect(code, visible, wide(chip.rect), h, gap).clamp_to(&canvas);
            let from_top = start.translate(0, canvas.top - start.top);
            let controls = notice.into_iter().chain(zoom);
            let blockers = controls.clone().chain(placed.iter().map(|c| c.rect));
            let (x, y) = [gap, 0]
                .into_iter()
                .find_map(|space| {
                    [start, from_top]
                        .into_iter()
                        .find_map(|r| free_slot(r, canvas, space, blockers.clone()))
                })
                .or_else(|| free_slot(start, canvas, gap, controls.clone()))
                .or_else(|| free_slot(from_top, canvas, gap, controls))
                .unwrap_or((start.left, start.top));
            chip.translate(x - chip.rect.left, y - chip.rect.top);
        }
        stacked
    }

    /// The divider before Copy, in physical pixels.
    fn divider(&self) -> RectF {
        let w = self.px(DIVIDER_W).max(1) as f32;
        let right = (self.copy.rect.left - self.px(DIVIDER_GAP)) as f32;
        let h = self.px(DIVIDER_H) as f32;
        let mid = (self.rect.top + self.rect.bottom) as f32 / 2.0;
        RectF {
            left: right - w,
            top: (mid - h / 2.0).round(),
            right,
            bottom: (mid + h / 2.0).round(),
        }
    }
}

fn clear(panel: Rect, other: Rect, gap: i32) -> bool {
    panel.right + gap <= other.left
        || panel.left >= other.right + gap
        || panel.bottom + gap <= other.top
        || panel.top >= other.bottom + gap
}

/// Search down from the preferred position, then along either side of the canvas.
fn free_slot(
    start: Rect,
    bounds: Rect,
    gap: i32,
    obstacles: impl Iterator<Item = Rect> + Clone,
) -> Option<(i32, i32)> {
    for x in [start.left, bounds.left, bounds.right - wide(start)] {
        let mut panel = start.translate(x - start.left, 0);
        while panel.bottom <= bounds.bottom {
            let blocker = obstacles
                .clone()
                .filter(|r| !clear(panel, *r, gap))
                .map(|r| r.bottom)
                .max();
            match blocker {
                Some(bottom) => panel = panel.translate(0, bottom + gap - panel.top),
                None => return Some((x, panel.top)),
            }
        }
    }
    None
}

/// The original per-code position, also used when the editor runs out of blank space.
fn chip_rect(code: Rect, bounds: Rect, w: i32, h: i32, gap: i32) -> Rect {
    let x = (code.left + code.right) / 2 - w / 2;
    let below = code.bottom + gap;
    let y = if below + h <= bounds.bottom {
        below
    } else {
        code.top - gap - h
    };
    let x = x.clamp(bounds.left, (bounds.right - w).max(bounds.left));
    let y = y.clamp(bounds.top, (bounds.bottom - h).max(bounds.top));
    Rect {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}

/// The chip of QR code `index` of `kind`, found at `code`: centred under it, above it when
/// there is no room below, and kept inside `bounds`. Its buttons are
/// [`ControlId::QrPrimary`] and [`ControlId::QrCopy`] of `index`, labelled by
/// [`qr_buttons`]; the kind's glyph and `label` are shown at the left, an email's cut before
/// its domain where it is long ([`email_label`]).
pub fn qr_chip(
    code: Rect,
    bounds: Rect,
    scale_percent: u32,
    label: String,
    kind: QrKind,
    index: u8,
) -> Chip {
    let px = |dip: f32| dip_to_px(dip, scale_percent);
    let buttons = qr_buttons(kind);
    let label = match kind {
        QrKind::Email => email_label(label),
        QrKind::Link | QrKind::Phone | QrKind::Text => label,
    };
    // What says where the primary button leads always fits whole, at the size the text is
    // drawn (whole pixels): only a link's path and plain text are cut at the edge.
    let whole = match kind {
        QrKind::Link => {
            let (scheme, host, _) = link_parts(&label);
            width_at_most(scheme) + width_at_most(host)
        }
        QrKind::Email | QrKind::Phone => width_at_most(&label),
        QrKind::Text => 0.0,
    };
    let whole = (whole * px(TEXT) as f32 / TEXT).ceil() as i32;
    let label_w = if label.is_empty() {
        0
    } else {
        px(GLYPH_GAP) + px(text_width(&label).min(LABEL_MAX)).max(whole)
    };
    let lead = px(GLYPH_INSET) + px(GLYPH) + label_w + px(LABEL_GAP);
    let primary_w = buttons
        .primary
        .map_or(0, |t| px(2.0 * PRIMARY_PAD + text_width(t)));
    let divider_room = 2 * px(DIVIDER_GAP) + px(DIVIDER_W).max(1);
    let w = lead + primary_w + divider_room + px(COPY) + px(PAD);
    let h = px(HEIGHT);

    let rect = chip_rect(code, bounds, w, h, px(OFFSET));

    let top = rect.top + (h - px(COPY)) / 2;
    let bottom = top + px(COPY);
    let copy_left = rect.right - px(PAD) - px(COPY);
    let mut copy = new_control(ControlId::QrCopy(index), ControlState::Normal);
    copy.tooltip = buttons.copy;
    copy.rect = Rect {
        left: copy_left,
        top,
        right: copy_left + px(COPY),
        bottom,
    };
    let primary = buttons.primary.map(|text| {
        let mut c = new_control(ControlId::QrPrimary(index), ControlState::Normal);
        c.tooltip = text;
        c.icon = kind_glyph(kind);
        let right = copy_left - divider_room;
        c.rect = Rect {
            left: right - primary_w,
            top,
            right,
            bottom,
        };
        c
    });
    Chip {
        rect,
        label,
        kind,
        primary,
        copy,
        scale_percent,
    }
}

/// Lays `chips` out attached to the markup toolbar at `toolbar`, as the overlay shows them:
/// `gap_px` from it and from each other, side by side in their order and centred on the toolbar, or
/// one under another, each centred on it, where the row is wider than `monitor`. Below the toolbar
/// when it lies below or inside `selection` and there is room; otherwise above it (where it does
/// not fit there either, below after all). Kept inside `monitor`.
pub fn place_qr_row(
    chips: &mut [Chip],
    toolbar: Rect,
    selection: Rect,
    monitor: Rect,
    gap_px: i32,
) {
    let Some(n) = i32::try_from(chips.len()).ok().filter(|n| *n > 0) else {
        return;
    };
    let gaps = gap_px.saturating_mul(n - 1);
    let row_w = chips
        .iter()
        .fold(gaps, |w, c| w.saturating_add(wide(c.rect)));
    let column = row_w > wide(monitor);
    let total_h = if column {
        chips
            .iter()
            .fold(gaps, |h, c| h.saturating_add(high(c.rect)))
    } else {
        chips.iter().map(|c| high(c.rect)).max().unwrap_or(0)
    };
    let below = toolbar.bottom.saturating_add(gap_px);
    let above = toolbar.top.saturating_sub(gap_px).saturating_sub(total_h);
    let fits_below = below.saturating_add(total_h) <= monitor.bottom;
    let fits_above = above >= monitor.top;
    let away_below = toolbar.bottom > selection.top;
    let top = if (away_below && fits_below) || (!fits_above && fits_below) {
        below
    } else {
        above
    };
    // Clamp into the monitor; `max` last, so the top stays inside if it is too tall.
    let top = top
        .min(monitor.bottom.saturating_sub(total_h))
        .max(monitor.top);
    let centre = ((i64::from(toolbar.left) + i64::from(toolbar.right)) / 2) as i32;
    let inside = |left: i32, w: i32| left.min(monitor.right.saturating_sub(w)).max(monitor.left);
    let mut x = inside(centre.saturating_sub(row_w / 2), row_w);
    let mut y = top;
    for c in chips {
        let (w, h) = (wide(c.rect), high(c.rect));
        let left = if column {
            inside(centre.saturating_sub(w / 2), w)
        } else {
            x
        };
        c.translate(left - c.rect.left, y - c.rect.top);
        if column {
            y = y.saturating_add(h).saturating_add(gap_px);
        } else {
            x = x.saturating_add(w).saturating_add(gap_px);
        }
    }
}

/// `r`'s width and height in pixels, as signed numbers (0 for an empty one).
fn wide(r: Rect) -> i32 {
    r.right.saturating_sub(r.left).max(0)
}

fn high(r: Rect) -> i32 {
    r.bottom.saturating_sub(r.top).max(0)
}

/// An estimate of `text`'s width in DIPs in Segoe UI Variable Text at 14 DIPs (the layout
/// is pure and cannot measure), a little generous so it is seldom cut: each character's
/// advance by its class (narrow punctuation, `i` and `l`; `f`, `t`, `r`, slashes and
/// spaces; `m`, `w` and `@`; capitals; wide East Asian; the rest).
fn text_width(text: &str) -> f32 {
    text.chars()
        .map(|c| match c {
            'i' | 'j' | 'l' | 'I' | '.' | ',' | ':' | ';' | '\'' | '!' | '|' => 3.5,
            'f' | 't' | 'r' | '/' | '\\' | '(' | ')' | '[' | ']' | '-' | ' ' => 5.0,
            'm' | 'w' | 'M' | 'W' | '@' | '%' => 12.5,
            'A'..='Z' => 9.0,
            '\u{2e80}'.. => 14.0,
            _ => 8.0,
        })
        .sum()
}

/// The most `text` can take in DIPs in Segoe UI Variable Text (or Segoe UI) at 14 DIPs: for
/// what must not be cut. Measured, each class by its widest character.
fn width_at_most(text: &str) -> f32 {
    text.chars()
        .map(|c| match c {
            'i' | 'j' | 'l' | '.' | ',' | ':' | ';' | '\'' => 3.5,
            ' ' | '!' | '(' | ')' | '[' | ']' | '{' | '}' | 'f' => 4.5,
            't' | 'r' => 5.0,
            '-' | '/' | '_' | '*' | 's' => 6.0,
            'c' | 'k' | 'v' | 'x' | 'y' | 'z' => 7.1,
            'a' | 'e' | 'h' | 'n' | 'u' | '$' | '0'..='9' => 8.0,
            'b' | 'd' | 'g' | 'o' | 'p' | 'q' | '#' => 8.4,
            'A'..='Z' if !matches!(c, 'M' | 'W') => 10.7,
            '+' | '=' | '^' | '~' | 'w' | '…' => 10.4,
            'm' | '&' => 12.2,
            _ => 14.0,
        })
        .sum()
}

/// An email's label as its chip shows it: whole where it fits, else the part before the `@`
/// cut with "…", so that the domain the mail goes to always shows whole.
fn email_label(label: String) -> String {
    if text_width(&label) <= LABEL_MAX {
        return label;
    }
    let Some((name, domain)) = label.rfind('@').map(|at| label.split_at(at)) else {
        return label;
    };
    let room = (LABEL_MAX - width_at_most(domain) - width_at_most("…")).max(LABEL_NAME_MIN);
    let mut used = 0.0;
    let mut kept = 0;
    for c in name.chars() {
        used += width_at_most(c.encode_utf8(&mut [0; 4]));
        if used > room {
            return format!("{}…{domain}", &name[..kept]);
        }
        kept += c.len_utf8();
    }
    label
}

/// The Segoe Fluent glyph of `kind`: Link, Mail, Phone, TextFont.
fn kind_glyph(kind: QrKind) -> char {
    match kind {
        QrKind::Link => '\u{E71B}',
        QrKind::Email => '\u{E715}',
        QrKind::Phone => '\u{E717}',
        QrKind::Text => '\u{E8D2}',
    }
}

/// The tooltip of `hovered` on chip `c`, placed as a bar button's ([`super::tooltip_for`])
/// and kept inside `bounds`: Copy's label ("Copy link", "Copy email", ...) when `hovered`
/// is its copy button; `None` otherwise (the primary button shows its label).
pub fn chip_tooltip(c: &Chip, hovered: ControlId, bounds: Rect) -> Option<Tooltip> {
    if hovered != c.copy.id {
        return None;
    }
    tooltip_below(&c.copy, c.scale_percent, bounds)
}

/// A link's label in three parts: the scheme with its "://", the host, and the rest (path,
/// query, fragment). Without "://" the whole label is the host.
fn link_parts(label: &str) -> (&str, &str, &str) {
    let host_start = label.find("://").map_or(0, |i| i + 3);
    let (scheme, rest) = label.split_at_checked(host_start).unwrap_or(("", label));
    let host_len = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (host, path) = rest.split_at_checked(host_len).unwrap_or((rest, ""));
    (scheme, host, path)
}

/// Paints WinUI's AccentButton in `r` in `state` (accent `[b, g, r, a]`, theme `dark`, at
/// `scale` percent): the accent fill (Secondary when hovered, Tertiary when pressed), its
/// 1-DIP edge and its darker bottom line; returns the colour of its text. A chip's primary
/// button and the recording's Start.
pub(crate) fn paint_accent_button(
    p: &mut Painter<'_>,
    r: RectF,
    state: ControlState,
    accent: [u8; 4],
    dark: bool,
    scale: u32,
) -> [u8; 4] {
    paint_accent_button_from(p, r, None, state, accent, dark, scale)
}

/// [`paint_accent_button`] blending from the look of state `from.0` into `state`, `from.1`
/// of the way (0.0 to 1.0): its fill, its edge and its text's colour mix as a bar button's
/// look does ([`super::Blend`]).
pub(crate) fn paint_accent_button_from(
    p: &mut Painter<'_>,
    r: RectF,
    from: Option<(ControlState, f32)>,
    state: ControlState,
    accent: [u8; 4],
    dark: bool,
    scale: u32,
) -> [u8; 4] {
    let px = |dip: f32| dip_to_px(dip, scale) as f32;
    let radius = px(BUTTON_RADIUS);
    let w = px(1.0).max(1.0);
    if let Some(c) = super::paint::theme(dark).contrast {
        // WinUI's contrast AccentButton: Highlight with HighlightText, swapped under the
        // pointer and while pressed, with a Highlight edge.
        let lit = |s: ControlState| {
            f32::from(u8::from(matches!(
                s,
                ControlState::Hovered | ControlState::Pressed
            )))
        };
        let mut k = lit(state);
        if let Some((old, t)) = from.filter(|(_, t)| *t < 1.0) {
            k = lit(old) + (k - lit(old)) * t.clamp(0.0, 1.0);
        }
        let fill = mix(c.highlight, c.highlight_text, k);
        p.fill_round_rect(r, radius, fill);
        p.stroke_round_rect(r.grow(-w), radius - w, 2.0 * w, c.highlight);
        return mix(c.highlight_text, c.highlight, k);
    }
    let (ink, ink_pressed) = on_accent(accent);
    // Its fill, how much of its edge it has, and its text's colour.
    let look = |state: ControlState| match state {
        ControlState::Pressed => (fade(accent, ACCENT_PRESSED), 0.0, ink_pressed),
        ControlState::Hovered => (fade(accent, ACCENT_HOVER), 1.0, ink),
        _ => (accent, 1.0, ink),
    };
    let (mut fill, mut edge, mut text) = look(state);
    if let Some((old, t)) = from.filter(|(_, t)| *t < 1.0) {
        let (f0, e0, t0) = look(old);
        fill = mix(f0, fill, t);
        edge = e0 + (edge - e0) * t.clamp(0.0, 1.0);
        text = mix(t0, text, t);
    }
    p.fill_round_rect(r, radius, fill);
    if edge > 0.0 {
        p.stroke_round_rect(
            r.grow(-w / 2.0),
            radius - w / 2.0,
            w,
            fade(ON_ACCENT_EDGE, edge),
        );
        let bottom = if dark {
            ON_ACCENT_BOTTOM_DARK
        } else {
            ON_ACCENT_BOTTOM_LIGHT
        };
        p.fill_round_band(r, radius, -w, fade(bottom, edge));
    }
    text
}

/// The colour of text on `accent` (`[b, g, r, a]`): black or white, whichever contrasts
/// more (WCAG). With Windows' accent shades (AccentLight2 dark, AccentDark1 light) that is
/// WinUI's TextOnAccentFillColorPrimary: black in the dark theme, white in the light one.
/// The second colour is TextOnAccentFillColorSecondary, for a pressed button.
pub(crate) fn on_accent(accent: [u8; 4]) -> ([u8; 4], [u8; 4]) {
    let lin = |c: u8| {
        let c = f32::from(c) / 255.0;
        if c <= 0.040_45 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let [b, g, r, _] = accent;
    let l = 0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b);
    // Contrast with black, (l + 0.05) / 0.05, against contrast with white, 1.05 / (l + 0.05).
    if (l + 0.05) * (l + 0.05) >= 0.05 * 1.05 {
        ([0x00, 0x00, 0x00, 0xff], [0x00, 0x00, 0x00, 0x80])
    } else {
        ([0xff, 0xff, 0xff, 0xff], [0xff, 0xff, 0xff, 0xb3])
    }
}

/// How button `b` shows: pressed (the overlay sets it), hovered, or at rest.
fn shown(b: &Control, hovered: Option<ControlId>) -> ControlState {
    match b.state {
        ControlState::Pressed => ControlState::Pressed,
        _ if hovered == Some(b.id) || b.state == ControlState::Hovered => ControlState::Hovered,
        _ => ControlState::Normal,
    }
}

/// Paints `c`, opaque, in the markup toolbar's look: the kind's glyph and the label at the
/// left (a link's host in the primary text colour, the rest in the secondary), the primary
/// button as WinUI's AccentButton in `accent` (`[b, g, r, a]`), a divider, then Copy's
/// glyph (the check while [`Control::copied`]). `hovered`, or a button's own `Hovered` or `Pressed` state, gives it that look. Its
/// shadow is made again each time: windows that paint a chip often use
/// [`paint_chip_with`].
pub fn paint_chip(
    p: &mut Painter<'_>,
    c: &Chip,
    hovered: Option<ControlId>,
    dark: bool,
    accent: [u8; 4],
) {
    paint_chip_with(p, c, hovered, dark, accent, &Backdrop::new(0.0), None, &[]);
}

/// [`paint_chip`], its shadow kept in `backdrop` between frames: acrylic over `behind`
/// (Windows' "Transparency effects" on), as the toolbar and flyouts are, its blurred
/// backdrop kept in `backdrop` too; opaque without. Its copy button's glyph cross-fades
/// with the check by its fade among `fades` ([`crate::CopyFades`]).
#[allow(clippy::too_many_arguments, reason = "one chip's full description")]
pub fn paint_chip_with(
    p: &mut Painter<'_>,
    c: &Chip,
    hovered: Option<ControlId>,
    dark: bool,
    accent: [u8; 4],
    backdrop: &Backdrop,
    behind: Option<Behind<'_>>,
    fades: &[CopyFade],
) {
    let under = behind.map(|b| Under {
        image: b.image,
        origin: b.origin,
        backdrop,
        dim: 0.0,
        hole: &[],
    });
    paint_chip_in(p, c, hovered, dark, accent, backdrop, under.as_ref(), fades);
}

/// [`paint_chip_with`] over `under` (the overlay's frozen screen with its dim).
#[allow(clippy::too_many_arguments, reason = "one chip's full description")]
pub(crate) fn paint_chip_in(
    p: &mut Painter<'_>,
    c: &Chip,
    hovered: Option<ControlId>,
    dark: bool,
    accent: [u8; 4],
    backdrop: &Backdrop,
    under: Option<&Under<'_>>,
    fades: &[CopyFade],
) {
    let t = theme(dark);
    let scale = c.scale_percent;
    let px = |dip: f32| dip_to_px(dip, scale) as f32;
    panel(p, c.rect, scale, dark, RADIUS, backdrop, under);
    let r = RectF::from(c.rect);
    let raise = px(TEXT_RAISE);
    let body = TextStyle {
        family: UI_FONT,
        size: px(TEXT),
        weight: 400,
        align: TextAlign::Start,
    };
    let icon = TextStyle {
        family: ICON_FONT,
        size: px(ICON),
        weight: 400,
        align: TextAlign::Center,
    };

    // The kind's glyph, and the label after it up to the buttons.
    let glyph_left = r.left + px(GLYPH_INSET);
    let glyph_box = RectF {
        left: glyph_left,
        right: glyph_left + px(GLYPH),
        ..r
    };
    glyph(p, kind_glyph(c.kind), glyph_box, &icon, t.icon_secondary);
    let divider = c.divider();
    if !c.label.is_empty() {
        let end = c
            .primary
            .as_ref()
            .map_or(divider.left - px(DIVIDER_GAP), |b| b.rect.left as f32);
        let label = RectF {
            left: glyph_box.right + px(GLYPH_GAP),
            top: r.top - raise,
            right: end - px(LABEL_GAP),
            bottom: r.bottom - raise,
        };
        let runs = match c.kind {
            QrKind::Link => {
                let (scheme, host, path) = link_parts(&c.label);
                [
                    (scheme, t.icon_secondary),
                    (host, t.icon),
                    (path, t.icon_secondary),
                ]
            }
            QrKind::Email | QrKind::Phone | QrKind::Text => {
                [(c.label.as_str(), t.icon), ("", t.icon), ("", t.icon)]
            }
        };
        // Each part after the one before, the last one shown cut with "…" at the edge.
        let mut left = label.left;
        for (text, color) in runs {
            if text.is_empty() {
                continue;
            }
            if left >= label.right {
                break;
            }
            p.text_lines(text, RectF { left, ..label }, &body, color, 1);
            left += p.text_width(text, &body);
        }
    }

    let radius = px(BUTTON_RADIUS);
    if let Some(b) = &c.primary {
        let br = RectF::from(b.rect);
        let state = shown(b, hovered);
        let text = paint_accent_button(p, br, state, accent, dark, c.scale_percent);
        let centred = TextStyle {
            align: TextAlign::Center,
            ..body
        };
        let label = RectF {
            top: br.top - raise,
            bottom: br.bottom - raise,
            ..br
        };
        p.text(b.tooltip, label, &centred, text);
    }

    p.fill_rect(divider, t.divider);

    // Copy: a subtle button, as the toolbar's.
    let cr = RectF::from(c.copy.rect);
    let (fill, ink) = match shown(&c.copy, hovered) {
        ControlState::Pressed => (Some(t.pressed), t.on_fill(t.icon_secondary)),
        ControlState::Hovered => (Some(t.hover), t.on_fill(t.icon)),
        _ => (None, t.icon),
    };
    if let Some(fill) = fill {
        p.fill_round_rect(cr, radius, fill);
    }
    paint_copy_glyph(p, &c.copy, COPY_GLYPH, cr, &icon, ink, t.success, fades);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_splits_into_scheme_host_and_rest() {
        assert_eq!(
            link_parts("https://example.com/menu?x=1"),
            ("https://", "example.com", "/menu?x=1")
        );
        assert_eq!(
            link_parts("http://example.com"),
            ("http://", "example.com", "")
        );
        assert_eq!(
            link_parts("https://example.com#top"),
            ("https://", "example.com", "#top")
        );
        assert_eq!(link_parts("example.com/a"), ("", "example.com", "/a"));
        assert_eq!(link_parts(""), ("", "", ""));
    }

    fn r(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    fn chips(n: u8, label: &str) -> Vec<Chip> {
        (0..n)
            .map(|i| {
                let code = r(0, 0, 10, 10);
                qr_chip(code, code, 100, label.to_owned(), QrKind::Link, i)
            })
            .collect()
    }

    /// Each chip's buttons lie inside it, where [`qr_chip`] put them relative to its panel.
    fn buttons_moved_with(c: &Chip, laid: &Chip) {
        let (dx, dy) = (c.rect.left - laid.rect.left, c.rect.top - laid.rect.top);
        assert_eq!(c.copy.rect, laid.copy.rect.translate(dx, dy));
        assert_eq!(
            c.primary.as_ref().map(|b| b.rect),
            laid.primary.as_ref().map(|b| b.rect.translate(dx, dy))
        );
    }

    /// A link's host is never cut: the chip grows past the usual label width to hold it,
    /// and only the path is cut.
    #[test]
    fn a_long_host_fits_whole_in_its_chip() {
        let host = "accounts.example.com.signin.oauth.session-verify.id-1830.evil.example";
        let label = format!("https://{host}/x");
        let code = r(0, 0, 10, 10);
        let wide = r(0, 0, 4000, 1000);
        let c = qr_chip(code, wide, 100, label, QrKind::Link, 0);
        let room = c.primary.as_ref().map_or(0, |b| b.rect.left)
            - c.rect.left
            - (GLYPH_INSET + GLYPH + GLYPH_GAP + LABEL_GAP) as i32;
        let need = width_at_most("https://") + width_at_most(host);
        assert!(
            need > LABEL_MAX,
            "the case needs a host wider than the usual label"
        );
        assert!(room as f32 >= need, "room {room}, host needs {need}");
    }

    #[test]
    fn editor_chips_use_the_margin_then_blank_space_below_or_above() {
        let canvas = r(0, 48, 800, 468);
        let picture = r(252, 110, 548, 406);
        let code = r(284, 142, 516, 374);
        let mut row = chips(1, "https://example.com");
        let original = row[0].clone();
        let mut place = |picture, words: &[Rect]| {
            assert_eq!(
                Chip::place_in_editor(&mut row, &[code], picture, canvas, None, None, words),
                1
            );
            buttons_moved_with(&row[0], &original);
            let panel = row[0].rect;
            assert_eq!(panel.left + panel.right, 800);
            assert!(panel.intersect(&code).is_none());
            panel
        };
        assert_eq!(place(picture, &[]).top, 414);
        assert_eq!(place(canvas, &[]).top, 382);
        assert_eq!(place(canvas, &[r(360, 390, 400, 400)]).bottom, 134);
    }

    #[test]
    fn editor_chips_clear_each_other_the_codes_and_the_notice_even_when_stacked() {
        let notice = r(155, 8, 345, 48);
        let codes = [r(180, 130, 245, 220), r(255, 130, 320, 220)];
        let zoom = r(220, 235, 280, 267);
        let mut row = chips(2, "https://example.com");
        let original = row.clone();
        for width in [800, 500] {
            let canvas = r(0, 0, width, 340);
            let placed = Chip::place_in_editor(
                &mut row,
                &codes,
                canvas,
                canvas,
                Some(notice),
                Some(zoom),
                &[],
            );
            assert_eq!(placed, 2);
            assert_eq!(row[0].rect.top, 56);
            assert_eq!(row[1].rect.top, if width == 800 { 56 } else { 275 });
            assert!(row[0].rect.intersect(&row[1].rect).is_none());
            let inside = r(6, 6, width - 6, 334);
            for (c, before) in row.iter().zip(&original) {
                buttons_moved_with(c, before);
                assert_eq!(c.rect.intersect(&inside), Some(c.rect));
                for other in [notice, zoom, codes[0], codes[1]] {
                    assert!(c.rect.intersect(&other).is_none());
                }
            }
        }
    }

    #[test]
    fn editor_chips_align_at_150_percent_and_long_links_stop_at_the_canvas_edge() {
        let canvas = r(0, 72, 1500, 702);
        let picture = r(24, 168, 1476, 600);
        let codes = [r(180, 300, 420, 540), r(1250, 300, 1450, 500)];
        let mut row = [
            qr_chip(
                codes[0],
                canvas,
                150,
                "https://example.com".into(),
                QrKind::Link,
                0,
            ),
            qr_chip(
                codes[1],
                canvas,
                150,
                "https://example.com/".repeat(12),
                QrKind::Link,
                1,
            ),
        ];
        assert_eq!(
            Chip::place_in_editor(&mut row, &codes, picture, canvas, None, None, &[]),
            2
        );
        assert_eq!(row[0].rect.top, 612);
        assert_eq!(row[1].rect.top, 612);
        assert!((row[0].rect.left + row[0].rect.right - 600).abs() <= 1);
        assert_eq!(row[1].rect.right, 1491);
        assert!(row[0].rect.right + 12 <= row[1].rect.left);
    }

    #[test]
    fn editor_chips_stay_visible_when_only_one_fits_in_the_stack() {
        let canvas = r(0, 0, 550, 286);
        let notice = r(115, 8, 435, 48);
        let codes = [
            r(15, 112, 175, 272),
            r(195, 112, 355, 272),
            r(375, 112, 535, 272),
        ];
        let mut row = chips(3, "https://example.com");
        let original = row.clone();
        let stacked =
            Chip::place_in_editor(&mut row, &codes, canvas, canvas, Some(notice), None, &[]);
        assert_eq!(stacked, 1);
        assert_eq!(row[0].rect.top, 56);
        for (i, chip) in row.iter().enumerate() {
            buttons_moved_with(chip, &original[i]);
            assert_eq!(chip.rect.intersect(&canvas), Some(chip.rect));
            assert!(chip.rect.intersect(&notice).is_none());
            assert!(
                row[..i]
                    .iter()
                    .all(|c| chip.rect.intersect(&c.rect).is_none())
            );
        }
    }

    #[test]
    fn qr_chips_line_up_beside_the_toolbar_away_from_the_selection() {
        let monitor = r(0, 0, 1920, 1080);
        let laid = chips(2, "https://example.com");
        let w = wide(laid[0].rect);
        let h = high(laid[0].rect);
        // The toolbar below the selection: one row under it, centred on it.
        let toolbar = r(200, 408, 600, 456);
        let mut row = laid.clone();
        place_qr_row(&mut row, toolbar, r(100, 100, 600, 400), monitor, 8);
        assert_eq!(row[0].rect.top, 456 + 8);
        assert_eq!(row[1].rect.top, 456 + 8);
        assert_eq!(row[1].rect.left, row[0].rect.right + 8);
        assert_eq!(row[0].rect.left + row[1].rect.right, 200 + 600);
        for (c, l) in row.iter().zip(&laid) {
            buttons_moved_with(c, l);
        }
        // The toolbar inside at the bottom of a whole-screen selection: above it.
        let toolbar = r(760, 1080 - 8 - 48, 1160, 1080 - 8);
        let mut row = laid.clone();
        place_qr_row(&mut row, toolbar, monitor, monitor, 8);
        assert_eq!(row[0].rect.bottom, toolbar.top - 8);
        // The toolbar above the selection: above it too.
        let toolbar = r(200, 100, 600, 148);
        let mut row = laid.clone();
        place_qr_row(&mut row, toolbar, r(100, 156, 600, 1080), monitor, 8);
        assert_eq!(row[0].rect.bottom, 100 - 8);
        // Too many for a row on the monitor: a column, each centred on the toolbar.
        let n = (1920 / w + 1) as u8;
        let laid = chips(n, "https://example.com");
        let mut column = laid.clone();
        let toolbar = r(200, 8, 600, 56);
        place_qr_row(&mut column, toolbar, r(100, 0, 600, 0), monitor, 8);
        for (i, c) in column.iter().enumerate() {
            assert_eq!(c.rect.top, 56 + 8 + i as i32 * (h + 8), "{i}");
            assert_eq!(c.rect.left + c.rect.right, 200 + 600);
        }
    }

    #[test]
    fn text_on_the_accent_contrasts_with_it() {
        let black = [0x00, 0x00, 0x00, 0xff];
        let white = [0xff, 0xff, 0xff, 0xff];
        // Windows' default blue: AccentLight2 (dark theme), AccentDark1 (light theme).
        assert_eq!(on_accent([0xff, 0xc2, 0x4c, 0xff]).0, black);
        assert_eq!(on_accent([0xb8, 0x5f, 0x00, 0xff]).0, white);
        assert_eq!(on_accent([0xff, 0xc2, 0x4c, 0xff]).1[3], 0x80);
        assert_eq!(on_accent([0xb8, 0x5f, 0x00, 0xff]).1[3], 0xb3);
    }
}
