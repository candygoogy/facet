//! The toast: a 40 DIP pill with a status
//! icon and one line of text. It is snip's one way of saying something short:
//!
//! - after the overlay has closed, at the top centre of the monitor the capture came from
//!   ([`toast_rect`]; the window code shows it, [`crate::window::Toast`]);
//! - while the overlay or the editor stays open, beside the bar the action belongs to
//!   ([`bar_toast`]): 8 DIP under the Text extractor's or the capture bar, beyond the
//!   Quick markup toolbar on the side away from the selection, under the editor's command
//!   row. It comes out from under its bar and never covers it.
//!
//! **The rule for every message:** a message never gets its own design. It is this toast,
//! called with a [`ToastKind`] (which picks the icon and how long it stays), one line of
//! text, and the bar it belongs to (which picks the place). Something that needs more (a
//! second sentence, a button, a picture) is not a message. The one exception is a colour
//! copied ([`ToastKind::Colour`]): its swatch takes the icon's slot and its value follows
//! the text. When a bar already shows what
//! was copied, the bar confirms it in place with a check on its copy button
//! ([`crate::CopiedCheck`]); otherwise the toast.
//!
//! Placement, layout and motion are pure; [`paint_toast`] (its surface alone:
//! [`paint_toast_surface`]) and [`paint_bar_toast`] paint.
//! Sizes are DIPs (CSS `.toast`: 16 px from the top, 40 px high,
//! padding 0 16 px 0 12 px, a 12 px gap, Body text). Colours are WinUI 3 (Fluent) theme
//! resources, named beside each, as `[b, g, r, a]` with straight alpha.

use std::time::Duration;

use snip_geometry::{Rect, RectF, Size, dip_to_px};
use snip_win::WinError;

use super::flyout::Behind;
use super::magnifier::ColorFormat;
use super::motion::landed_left;
use super::paint::{SHADOW_REACH_DIP, acrylic_layers, panel};
use super::preview::Surface;
use crate::easing::decelerate;
use crate::painter::{Backdrop, ICON_FONT, Painter, TextAlign, TextStyle, UI_FONT, Under};
use crate::renderer::Renderer;

/// What the toast says: Snipping Tool's `ToastFirstLine`, as on the card.
pub const TOAST_TEXT: &str = "Screenshot copied to clipboard";
/// What the toast says when the screenshot was auto-saved as well.
pub const TOAST_TEXT_SAVED: &str = "Screenshot copied and saved";

/// What the toast says when the colour picker's value was copied (`ColorPicker/ConfirmationMessage`).
pub const TOAST_TEXT_COLOUR: &str = "Colour copied";

/// What the toast says after Windows' own Alt+PrtScn copied the active window (not in Snipping
/// Tool).
pub const TOAST_TEXT_WINDOW: &str = "Window copied to clipboard";

/// What the toast says after copying a picture as a PNG file.
pub const TOAST_TEXT_PNG_FILE: &str = "PNG file copied to clipboard";

/// What the toast says when a picture was pinned to the screen ([`ToastKind::Pinned`]).
pub const TOAST_TEXT_PINNED: &str = "Pinned to screen";

/// What the toast says when "Pin from clipboard" finds no picture there ([`ToastKind::Note`]).
pub const TOAST_TEXT_NO_PICTURE: &str = "There\u{2019}s no picture on the clipboard";

/// What the toast says when the Text extractor copied an area's text (Scan
/// text's own `QR_TEXT_COPIED`, "Text copied").
pub const TOAST_TEXT_TEXT: &str = snip_text::QR_TEXT_COPIED;

/// What the capture overlay says in Window mode while there is no window to pick
/// (`WindowSelectionFailed/ErrorMessage`): a lasting note under the capture bar
/// ([`lasting_toast_clock`]).
pub const NO_WINDOWS_TEXT: &str = "There are no windows to select";

/// The most characters of another program's window title a message shows, "…" included.
const TITLE_CHARS: usize = 40;

/// The most characters of a window's name [`hides_itself_line`] and
/// [`crate::PreviewNote::hides_itself`] show, whatever they are given: room for a shaped
/// title and its quotes.
pub(crate) const NAME_CHARS: usize = TITLE_CHARS + 2;

/// How a message names another program's window: its `name` on one line of at most 40
/// characters, without control, direction or invisible characters
/// ([`snip_text::one_line`]); in quotes when it is the window's own title (`titled`), text
/// that program chose. "A window" when nothing is left.
pub fn hidden_window_name(name: &str, titled: bool) -> String {
    let line = snip_text::one_line(name, TITLE_CHARS);
    if line.is_empty() {
        "A window".to_owned()
    } else if titled {
        format!("\u{201C}{line}\u{201D}")
    } else {
        line
    }
}

/// What a message says when another program's window `name` ([`hidden_window_name`])
/// hides itself from screenshots (its display affinity): what is behind it shows instead,
/// or it shows black (`black`). The overlay's notice and the toast after Windows'
/// Alt+PrtScn say it alike. `name` is cut and cleaned again here, so no caller can put more
/// than one short line of it in a message.
pub fn hides_itself_line(name: &str, black: bool) -> String {
    let then = if black {
        "it shows black"
    } else {
        "what\u{2019}s behind it shows instead"
    };
    let name = snip_text::one_line(name, NAME_CHARS);
    format!("{name} hides itself from screenshots, so {then}")
}

/// What the toast says for a window that hides itself once [`kept_line`] keeps no more.
pub const HIDES_ITSELF_TEXT: &str = "A window hides itself from screenshots";

/// How many lines made at run time [`kept_line`] keeps.
const KEPT_LINES: usize = 32;

/// `line`, made at run time (a window's name in it), kept for the rest of the run so the
/// top-centre toast, whose texts are static ([`ToastSays::Say`]), can say it: each distinct
/// line once, at most [`KEPT_LINES`] of them; past them, `None`.
pub fn kept_line(line: String) -> Option<&'static str> {
    static KEPT: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
    let mut kept = KEPT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(k) = kept.iter().find(|k| **k == line) {
        return Some(k);
    }
    if kept.len() >= KEPT_LINES {
        return None;
    }
    let k: &'static str = Box::leak(line.into_boxed_str());
    kept.push(k);
    Some(k)
}

/// What the toast says: [`TOAST_TEXT_SAVED`] when the screenshot is auto-saved too, else
/// [`TOAST_TEXT`].
pub fn toast_text(saved: bool) -> &'static str {
    if saved { TOAST_TEXT_SAVED } else { TOAST_TEXT }
}

/// Which of the top-centre toast's texts it shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ToastSays {
    /// [`TOAST_TEXT`].
    Copied,
    /// [`TOAST_TEXT_SAVED`]: the screenshot is auto-saved too.
    CopiedAndSaved,
    /// [`TOAST_TEXT_COLOUR`]: the colour picker's value is on the clipboard; the toast shows
    /// its swatch and value ([`ToastKind::Colour`]).
    ColourCopied(ToastColour),
    /// [`TOAST_TEXT_WINDOW`]: Windows' Alt+PrtScn put the active window on the clipboard.
    WindowCopied,
    /// Facet's Alt+PrtScn also started an automatic save.
    WindowCopiedAndSaved,
    /// [`TOAST_TEXT_TEXT`]: the Text extractor put an area's text on the clipboard.
    TextCopied,
    /// Any other message: its kind (the icon and how long it holds) and its one line.
    Say(ToastKind, &'static str),
}

impl ToastSays {
    /// The screenshot's toast: [`ToastSays::CopiedAndSaved`] when `saved`.
    pub fn screenshot(saved: bool) -> ToastSays {
        if saved {
            ToastSays::CopiedAndSaved
        } else {
            ToastSays::Copied
        }
    }

    /// The text.
    pub fn text(self) -> &'static str {
        match self {
            ToastSays::Copied => TOAST_TEXT,
            ToastSays::CopiedAndSaved => TOAST_TEXT_SAVED,
            ToastSays::ColourCopied(_) => TOAST_TEXT_COLOUR,
            ToastSays::WindowCopied => TOAST_TEXT_WINDOW,
            ToastSays::WindowCopiedAndSaved => "Window copied and saved",
            ToastSays::TextCopied => TOAST_TEXT_TEXT,
            ToastSays::Say(_, text) => text,
        }
    }

    /// What it is: [`ToastKind::Done`] for the fixed texts, which all say something was
    /// copied; [`ToastKind::Colour`] for a colour.
    pub fn kind(self) -> ToastKind {
        match self {
            ToastSays::Say(kind, _) => kind,
            ToastSays::ColourCopied(c) => ToastKind::Colour(c),
            _ => ToastKind::Done,
        }
    }
}

/// A colour a toast shows ([`ToastKind::Colour`]): its swatch and its value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ToastColour {
    /// The colour, `[b, g, r, a]`.
    pub color: [u8; 4],
    /// How its value is written, as it was copied.
    pub format: ColorFormat,
}

impl ToastColour {
    /// Its value, such as `#07C82C` or `rgb(7, 200, 44)`.
    pub fn value(self) -> String {
        self.format.text(self.color)
    }
}

/// What a message is, told apart only by the toast's icon (InfoBar's circle and glyph) and
/// by how long it holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ToastKind {
    /// Something was done ("Text copied", "File saved"): a green check, 1.5 s.
    Done,
    /// Something to know ("There was no text detected"): a blue "i", 3 s.
    Note,
    /// Something went wrong, nothing lost (a recognition failure): an amber "!", 3 s.
    Problem,
    /// A colour was copied: done, as [`ToastKind::Done`], with the colour's swatch in the
    /// icon's place and its value after the text.
    Colour(ToastColour),
    /// A picture was pinned to the screen: done, as [`ToastKind::Done`], with the Pin glyph
    /// (U+E718) in the green circle instead of the check.
    Pinned,
}

impl ToastKind {
    /// How long a toast of this kind holds, fully shown, between its entrance and its
    /// leave: the "copied" toast's 1.5 s for what was done; Snipping Tool's card's 3 s
    /// (3.19 s measured) for the rest.
    pub const fn hold(self) -> Duration {
        // Holds, not motion: how long a message stays readable, outside the motion table.
        match self {
            ToastKind::Done | ToastKind::Colour(_) | ToastKind::Pinned => {
                Duration::from_millis(1500)
            }
            ToastKind::Note | ToastKind::Problem => Duration::from_millis(3000),
        }
    }
}

/// A message, as every caller gives it to the toast.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ToastMessage<'a> {
    /// What it is.
    pub kind: ToastKind,
    /// One line, sentence case, no final full stop.
    pub text: &'a str,
}

/// The toast's motion (Fluent's "normal" and "fast" durations): it
/// travels [`TOAST_ENTER_DIP`] in [`TOAST_ENTER_MOVE`] on [`decelerate`], aimed
/// [`snip_geometry::design::motion::LAND_DIP`] past its place and stopping there (in place
/// about 65 ms in, as the toast window lands), while it fades in
/// linearly over [`TOAST_ENTER_FADE`]; after its hold it fades out evenly over
/// [`TOAST_LEAVE`] without moving (on Fluent's accelerate the
/// fade hung, then snapped).
pub const TOAST_ENTER_DIP: f32 = 12.0;
/// See [`TOAST_ENTER_DIP`].
pub const TOAST_ENTER_MOVE: Duration =
    Duration::from_millis(snip_geometry::design::motion::NORMAL_MS);
/// See [`TOAST_ENTER_DIP`].
pub const TOAST_ENTER_FADE: Duration =
    Duration::from_millis(snip_geometry::design::motion::MOVING_FADE_MS);
/// See [`TOAST_ENTER_DIP`].
pub const TOAST_LEAVE: Duration = Duration::from_millis(snip_geometry::design::motion::FAST_MS);
/// Between a bar and its toast, in DIPs: the gap snip keeps between a toolbar and its
/// selection.
pub const BAR_TOAST_GAP_DIP: f32 = 8.0;

/// Distance from the top of the work area, in DIPs.
const TOP_DIP: f32 = 16.0;
/// Height of one line's toast, in DIPs, and what each further line adds.
pub(crate) const HEIGHT_DIP: f32 = 40.0;
const LINE_DIP: f32 = 20.0;
/// Padding left (before the icon) and right (after the text), in DIPs.
const PAD_LEFT_DIP: f32 = 12.0;
const PAD_RIGHT_DIP: f32 = 16.0;
/// Between the icon and the text, in DIPs.
const GAP_DIP: f32 = 12.0;
/// The status icon, in DIPs, and its distance from the toast's top (centred on one line).
const ICON_DIP: f32 = 16.0;
const ICON_TOP_DIP: f32 = (HEIGHT_DIP - ICON_DIP) / 2.0;
/// Body text: 14 px.
const TEXT_SIZE_DIP: f32 = 14.0;
/// The text's widest line before it wraps, in DIPs, and the most lines it takes.
const TEXT_MAX_DIP: f32 = 480.0;
const MAX_LINES: u8 = 3;
/// OverlayCornerRadius, for the surfaces it paints.
const RADIUS_DIP: f32 = 8.0;
/// A colour's swatch in the icon's slot: ControlCornerRadius, and its 1 DIP edge, so a
/// white or a black swatch still reads on the acrylic.
const SWATCH_RADIUS_DIP: f32 = 4.0;
const SWATCH_EDGE_DIP: f32 = 1.0;
/// Between the text and a colour's value, in DIPs.
const VALUE_GAP_DIP: f32 = 8.0;

/// Icon font glyphs: the InfoBar's filled circle and what is drawn on it.
const STATUS_CIRCLE: &str = "\u{F136}";
const STATUS_CHECK: &str = "\u{F13E}";
const STATUS_INFO: &str = "\u{F13F}";
const STATUS_EXCLAMATION: &str = "\u{F13C}";
/// The Pin glyph, smaller than the status glyphs (which fill the circle's em box) so it
/// sits inside the circle.
const STATUS_PIN: &str = "\u{E718}";
const PIN_GLYPH_DIP: f32 = 10.0;

/// The text's style at `scale_percent`: Body, regular.
fn text_style(scale_percent: u32) -> TextStyle {
    TextStyle {
        family: UI_FONT,
        size: dip_to_px(TEXT_SIZE_DIP, scale_percent) as f32,
        weight: 400,
        align: TextAlign::Start,
    }
}

/// The width in pixels of `text` (from [`toast_text`]) at `scale_percent`, measured with
/// `renderer`'s fonts. [`toast_rect`] takes it.
pub fn toast_text_width(
    renderer: &Renderer,
    text: &str,
    scale_percent: u32,
) -> Result<f32, WinError> {
    measure_toast_text(renderer, text, scale_percent).map(|t| t.width)
}

/// The width in pixels of what `message` writes on its line at `scale_percent`: its text,
/// and for a colour ([`ToastKind::Colour`]) the gap and its value after it. [`toast_rect`]
/// takes it.
pub fn toast_message_width(
    renderer: &Renderer,
    message: &ToastMessage<'_>,
    scale_percent: u32,
) -> Result<f32, WinError> {
    let text = toast_text_width(renderer, message.text, scale_percent)?;
    let ToastKind::Colour(c) = message.kind else {
        return Ok(text);
    };
    let value = toast_text_width(renderer, &c.value(), scale_percent)?;
    Ok(text + dip_to_px(VALUE_GAP_DIP, scale_percent) as f32 + value)
}

/// A toast's text measured at a scale ([`measure_toast_text`]): how wide it paints, in
/// pixels (one line's, or the wrapping width), and on how many lines.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ToastText {
    /// Pixels.
    pub width: f32,
    /// 1 to 3.
    pub lines: u8,
}

impl ToastText {
    /// One line `width` pixels wide.
    pub fn line(width: f32) -> ToastText {
        ToastText { width, lines: 1 }
    }

    /// This text, measured at scale `from`, at scale `to` (its toast's bar moved to a
    /// monitor of another scale): its width scaled, its lines the same.
    pub fn rescaled(self, from: u32, to: u32) -> ToastText {
        if from == to {
            return self;
        }
        ToastText {
            width: self.width * to as f32 / from.max(1) as f32,
            ..self
        }
    }
}

/// Measures `text` for a toast at `scale_percent` with `renderer`'s fonts: one line up to
/// 480 DIP, else wrapped at 480 DIP on up to three lines.
pub fn measure_toast_text(
    renderer: &Renderer,
    text: &str,
    scale_percent: u32,
) -> Result<ToastText, WinError> {
    let mut target = renderer.offscreen(Size { w: 1, h: 1 })?;
    let mut p = target.begin()?;
    let style = text_style(scale_percent);
    let width = p.text_width(text, &style);
    let max = dip_to_px(TEXT_MAX_DIP, scale_percent) as f32;
    let measured = if width <= max {
        ToastText::line(width)
    } else {
        let lines = p.wrapped_lines(text, &style, max, MAX_LINES);
        ToastText {
            width: max,
            lines: lines.clamp(2, MAX_LINES),
        }
    };
    p.finish()?;
    Ok(measured)
}

/// The toast's size for `text` at `scale_percent`: its padding, icon and text wide, 40
/// DIPs high and 20 more for each further line, pixels.
fn toast_size(text: ToastText, scale_percent: u32) -> (i32, i32) {
    let px = |dip| dip_to_px(dip, scale_percent);
    let w = text.width.max(0.0).ceil() as i32;
    let lines = text.lines.clamp(1, MAX_LINES);
    (
        px(PAD_LEFT_DIP + ICON_DIP + GAP_DIP) + w + px(PAD_RIGHT_DIP),
        px(HEIGHT_DIP + LINE_DIP * f32::from(lines - 1)),
    )
}

/// Where the toast goes: centred at the top of `work_area`, 16 DIPs down, 40 DIPs high,
/// as wide as its padding, icon and `text_width` (pixels, from [`toast_text_width`]), in
/// physical pixels at `scale_percent`.
pub fn toast_rect(work_area: Rect, scale_percent: u32, text_width: f32) -> Rect {
    let (width, height) = toast_size(ToastText::line(text_width), scale_percent);
    let left = work_area.left + (work_area.right - work_area.left - width) / 2;
    let top = work_area.top + dip_to_px(TOP_DIP, scale_percent);
    Rect {
        left,
        top,
        right: left + width,
        bottom: top + height,
    }
}

/// Which side of its bar a toast sits on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ToastSide {
    /// Under the bar: it comes out of the bar's bottom edge, downward.
    Below,
    /// Over the bar: it comes out of the bar's top edge, upward.
    Above,
}

/// The bar a toast belongs to, and the side it sits on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ToastAnchor {
    /// The bar's rectangle, pixels: the extractor's or the picker's bar, Quick markup's
    /// toolbar, or the editor's command row.
    pub bar: Rect,
    /// The side the toast sits on ([`toast_side`]).
    pub side: ToastSide,
}

/// Which side of `bar` a toast for `text` sits on at `scale` inside `area` (the monitor,
/// or the window): away from `away_from` (the selection the bar stands beside; below
/// without one), or the other way should there be no room on that side.
pub fn toast_side(
    bar: Rect,
    away_from: Option<Rect>,
    area: Rect,
    scale: u32,
    text: ToastText,
) -> ToastSide {
    let reach = dip_to_px(BAR_TOAST_GAP_DIP, scale) + toast_size(text, scale).1;
    let fits_below = bar.bottom + reach <= area.bottom;
    let fits_above = bar.top - reach >= area.top;
    let wanted = match away_from {
        Some(s) if bar.top + bar.bottom < s.top + s.bottom => ToastSide::Above,
        _ => ToastSide::Below,
    };
    match wanted {
        ToastSide::Below if !fits_below && fits_above => ToastSide::Above,
        ToastSide::Above if !fits_above && fits_below => ToastSide::Below,
        w => w,
    }
}

/// Where a toast for `text` rests beside `anchor` at `scale`: [`BAR_TOAST_GAP_DIP`] from
/// the bar's edge on its side, centred on the bar, moved sideways to stay inside `area`
/// where it can.
pub fn bar_toast_rect(anchor: ToastAnchor, area: Rect, scale: u32, text: ToastText) -> Rect {
    let (w, h) = toast_size(text, scale);
    let gap = dip_to_px(BAR_TOAST_GAP_DIP, scale);
    let bar = anchor.bar;
    let centred = bar.left + (bar.right - bar.left - w) / 2;
    let left = centred.min(area.right - w).max(area.left);
    let top = match anchor.side {
        ToastSide::Below => bar.bottom + gap,
        ToastSide::Above => bar.top - gap - h,
    };
    Rect {
        left,
        top,
        right: left + w,
        bottom: top + h,
    }
}

/// How long a toast takes to come in: its travel, and its fade within it.
const TOAST_ENTRANCE: Duration = if TOAST_ENTER_MOVE.as_nanos() > TOAST_ENTER_FADE.as_nanos() {
    TOAST_ENTER_MOVE
} else {
    TOAST_ENTER_FADE
};

/// How long a toast's entrance moves: its fade, as its travel lands within it
/// ([`landed_left`]). Its hold still counts from [`TOAST_ENTRANCE`].
pub(super) const TOAST_ENTER_MOTION: Duration = TOAST_ENTER_FADE;

/// How a toast shows `since` it appeared, holding `hold`: its opacity (0 to 1) and the
/// share of its travel still to go (1 at the start, 0 at rest); `None` once it has gone.
/// `dismissed`, from its start, is when something took its place early (a flyout or a
/// menu opened, the Windows way): it fades out from there as after its hold, from the
/// opacity it had and where it was, without moving. Without "Animation effects" it is all
/// there at once for its hold (or until dismissed), then gone.
pub fn toast_motion(
    since: Duration,
    hold: Duration,
    dismissed: Option<Duration>,
    animations: bool,
) -> Option<(f32, f32)> {
    let leaves = toast_leaves(hold, dismissed, animations);
    if !animations {
        return (since < leaves).then_some((1.0, 0.0));
    }
    let share = |d: Duration, of: Duration| (d.as_secs_f32() / of.as_secs_f32()).min(1.0);
    let coming = |t: Duration| {
        if t < TOAST_ENTRANCE {
            let fade = share(t, TOAST_ENTER_FADE);
            let travel = decelerate(share(t, TOAST_ENTER_MOVE));
            (fade, landed_left(travel, TOAST_ENTER_DIP))
        } else {
            (1.0, 0.0)
        }
    };
    if since < leaves {
        return Some(coming(since));
    }
    let out = since - leaves;
    if out >= TOAST_LEAVE {
        return None;
    }
    let (from, to_go) = coming(leaves);
    Some((from * (1.0 - share(out, TOAST_LEAVE)), to_go))
}

/// How a toast beside its bar goes on when a newer one takes its place, as the toast window
/// does (the toast host's `replaced`): the old one was shown `since` ago, holding `hold`
/// (and `dismissed`, if it was). `Some` is the newer one's clock: it keeps the old one's
/// place and opacity, with no second entrance (still entering, the entrance goes on and the
/// newer hold counts from its end; at rest, the hold starts again now), and the content
/// cross-fades ([`paint_bar_toast_replacing`]). `None` when the old one is leaving or gone,
/// or without "Animation effects": the newer one comes in as any toast does.
pub fn bar_toast_replaced(
    since: Duration,
    hold: Duration,
    dismissed: Option<Duration>,
    animations: bool,
) -> Option<Duration> {
    (animations && since < toast_leaves(hold, dismissed, true)).then(|| since.min(TOAST_ENTRANCE))
}

/// When a toast holding `hold` starts to leave, from its start: after its entrance and
/// hold, or when `dismissed` if sooner. Without "Animation effects", when it is gone.
pub fn toast_leaves(hold: Duration, dismissed: Option<Duration>, animations: bool) -> Duration {
    let normal = if animations {
        TOAST_ENTRANCE + hold
    } else {
        hold
    };
    dismissed.map_or(normal, |d| d.min(normal))
}

/// When a toast holding `hold` (and `dismissed`, if it was) is gone, from its start.
pub fn toast_gone(hold: Duration, dismissed: Option<Duration>, animations: bool) -> Duration {
    toast_leaves(hold, dismissed, animations)
        + if animations {
            TOAST_LEAVE
        } else {
            Duration::ZERO
        }
}

/// Whether a toast holding `hold` (and `dismissed`, if it was) moves or fades `since` it
/// appeared: it needs a frame at every refresh.
pub fn toast_moving(
    since: Duration,
    hold: Duration,
    dismissed: Option<Duration>,
    animations: bool,
) -> bool {
    let leaves = toast_leaves(hold, dismissed, true);
    animations
        && ((since < TOAST_ENTER_MOTION && since < leaves)
            || (since >= leaves && since < toast_gone(hold, dismissed, true)))
}

/// The clock of a message that lasts while what it says holds ("There are no windows to
/// select"), for [`bar_toast`]: shown `shown` ago, and taken away `left` ago if it was.
/// It comes in as a toast does, then holds without a timer, and leaves as a dismissed
/// toast: the `since` and `dismissed` to give [`bar_toast`] and [`toast_moving`] with a
/// [`ToastKind::Note`].
pub fn lasting_toast_clock(
    shown: Duration,
    left: Option<Duration>,
) -> (Duration, Option<Duration>) {
    match left {
        None => (shown.min(TOAST_ENTRANCE), None),
        Some(left) => {
            let at = shown.saturating_sub(left).min(TOAST_ENTRANCE);
            (at + left, Some(at))
        }
    }
}

/// A toast beside its bar at a moment ([`bar_toast`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BarToast<'a> {
    /// What it says.
    pub message: ToastMessage<'a>,
    /// Its bar and side.
    pub anchor: ToastAnchor,
    /// Where it rests, pixels.
    pub rest: Rect,
    /// How far it is from there now, pixels, down: towards its bar while it comes out.
    pub offset: i32,
    /// How opaque it is, 0 to 255.
    pub opacity: u8,
    /// The scale, in percent.
    pub scale: u32,
}

impl BarToast<'_> {
    /// Where it is now, pixels.
    pub fn now(&self) -> Rect {
        self.rest.translate(0, self.offset)
    }

    /// Where it paints now, shadow included, pixels.
    pub fn area(&self) -> Rect {
        let reach = dip_to_px(SHADOW_REACH_DIP, self.scale) + 1;
        let r = self.now();
        Rect {
            left: r.left - reach,
            top: r.top - reach,
            right: r.right + reach,
            bottom: r.bottom + reach,
        }
    }

    /// Where it paints at rest, shadow included, pixels: [`BarToast::area`] before its
    /// offset moves it.
    fn rest_area(&self) -> RectF {
        RectF::from(self.at_rest().area())
    }

    /// This toast at rest, all shown: what the pictures kept between frames are made for.
    pub fn at_rest(&self) -> Self {
        BarToast {
            offset: 0,
            opacity: 255,
            ..*self
        }
    }
}

/// The toast saying `message` (its text measured as `text`) beside `anchor`, inside
/// `area`, at `scale`, `since` it appeared (and `dismissed`, from its start, if a flyout
/// or a menu took its place: [`toast_motion`]); `None` once it has gone. It comes out from
/// under its bar: it starts [`TOAST_ENTER_DIP`] towards the bar (behind its edge; paint it
/// before the bar) and moves out to its place.
#[allow(clippy::too_many_arguments, reason = "one toast's full description")]
pub fn bar_toast<'a>(
    anchor: ToastAnchor,
    message: ToastMessage<'a>,
    text: ToastText,
    area: Rect,
    scale: u32,
    since: Duration,
    dismissed: Option<Duration>,
    animations: bool,
) -> Option<BarToast<'a>> {
    let (opacity, to_go) = toast_motion(since, message.kind.hold(), dismissed, animations)?;
    let travel = (dip_to_px(TOAST_ENTER_DIP, scale) as f32 * to_go).round() as i32;
    let offset = match anchor.side {
        ToastSide::Below => -travel,
        ToastSide::Above => travel,
    };
    Some(BarToast {
        message,
        anchor,
        rest: bar_toast_rect(anchor, area, scale, text),
        offset,
        opacity: (opacity.clamp(0.0, 1.0) * 255.0).round() as u8,
        scale,
    })
}

/// Where everything on the toast is, in physical pixels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToastLayout {
    /// The toast.
    pub toast: Rect,
    /// The status icon, centred on the first line.
    pub icon: Rect,
    /// The text's lines: from after the icon to the right padding; one line is the
    /// toast's height, more are 20 DIPs each with 10 DIPs over and under.
    pub text: Rect,
    /// How many lines.
    pub lines: u8,
    /// The scale, in percent (100 = 96 DPI).
    pub scale_percent: u32,
}

/// Lays out the toast `toast` (from [`toast_rect`] or [`bar_toast_rect`], or moved): its
/// height tells its lines.
pub fn toast_layout(toast: Rect, scale_percent: u32) -> ToastLayout {
    let px = |dip| dip_to_px(dip, scale_percent);
    let extra = (toast.bottom - toast.top - px(HEIGHT_DIP)).max(0);
    let lines =
        (1 + (extra + px(LINE_DIP) / 2) / px(LINE_DIP).max(1)).clamp(1, i32::from(MAX_LINES)) as u8;
    let pad_v = if lines > 1 {
        px((HEIGHT_DIP - LINE_DIP) / 2.0)
    } else {
        0
    };
    let icon_left = toast.left + px(PAD_LEFT_DIP);
    let icon_top = toast.top + px(ICON_TOP_DIP);
    ToastLayout {
        toast,
        icon: Rect {
            left: icon_left,
            top: icon_top,
            right: icon_left + px(ICON_DIP),
            bottom: icon_top + px(ICON_DIP),
        },
        text: Rect {
            left: toast.left + px(PAD_LEFT_DIP + ICON_DIP + GAP_DIP),
            top: toast.top + pad_v,
            right: toast.right - px(PAD_RIGHT_DIP),
            bottom: toast.bottom - pad_v,
        },
        lines,
        scale_percent,
    }
}

/// What [`paint_toast`] paints.
pub struct ToastView<'a> {
    /// Where things are.
    pub layout: &'a ToastLayout,
    /// What it says and its icon.
    pub message: ToastMessage<'a>,
    /// Windows' dark mode.
    pub dark: bool,
    /// What is under the content.
    pub surface: Surface,
}

/// The colours of one theme.
struct Theme {
    /// AcrylicBackgroundFillColorDefault's tint, as the opaque fallback.
    solid: [u8; 4],
    /// SurfaceStrokeColorFlyout.
    surface_stroke: [u8; 4],
    /// TextFillColorPrimary.
    text: [u8; 4],
    /// SystemFillColorSuccess.
    success: [u8; 4],
    /// A fixed blue, never the accent (an accent may be red and read as an error): the
    /// light and dark accent defaults, #005FB8 and #60CDFF.
    note: [u8; 4],
    /// SystemFillColorCaution.
    caution: [u8; 4],
    /// The glyph on the circle (TextFillColorInverse).
    on_status: [u8; 4],
    /// A colour's value (TextFillColorSecondary).
    value: [u8; 4],
    /// A colour swatch's edge: the board's 40 % white on dark, its match on light.
    swatch_edge: [u8; 4],
}

/// The colours of theme `dark`, or of the contrast theme while one is on: Window with a
/// WindowText edge and text, the status circles in WindowText with a Window glyph.
fn toast_theme(dark: bool) -> Theme {
    match crate::contrast::current() {
        Some(c) => Theme {
            solid: c.window,
            surface_stroke: c.text,
            text: c.text,
            success: c.text,
            note: c.text,
            caution: c.text,
            on_status: c.window,
            value: c.text,
            swatch_edge: c.text,
        },
        None if dark => DARK,
        None => LIGHT,
    }
}

/// The card's values (`controls::preview`), so both read alike.
const DARK: Theme = Theme {
    solid: [0x2c, 0x2c, 0x2c, 0xff],
    surface_stroke: [0x75, 0x75, 0x75, 0x66],
    text: [0xff, 0xff, 0xff, 0xff],
    success: [0x5f, 0xcb, 0x6c, 0xff],
    note: [0xff, 0xcd, 0x60, 0xff],
    caution: [0x00, 0xe1, 0xfc, 0xff],
    on_status: [0x00, 0x00, 0x00, 0xff],
    value: [0xff, 0xff, 0xff, 0xc5],
    swatch_edge: [0xff, 0xff, 0xff, 0x66],
};

const LIGHT: Theme = Theme {
    solid: [0xfc, 0xfc, 0xfc, 0xff],
    surface_stroke: [0x00, 0x00, 0x00, 0x1a],
    text: [0x00, 0x00, 0x00, 0xe4],
    success: [0x0f, 0x7b, 0x0f, 0xff],
    note: [0xb8, 0x5f, 0x00, 0xff],
    caution: [0x00, 0x5d, 0x9d, 0xff],
    on_status: [0xff, 0xff, 0xff, 0xff],
    value: [0x00, 0x00, 0x00, 0x9e],
    swatch_edge: [0x00, 0x00, 0x00, 0x66],
};

/// Paints the toast of `view`: surface (acrylic layers for [`Surface::System`], all of it
/// for [`Surface::Solid`]), its icon and its text. The window fades it as a whole.
pub fn paint_toast(p: &mut Painter<'_>, view: &ToastView<'_>) {
    paint_toast_surface(p, view);
    paint_insides(p, view.layout, &view.message, view.dark);
}

/// Paints only the surface of [`paint_toast`]'s toast (its acrylic layers or its opaque
/// fill and edge), without its icon and text: under a newer toast's cross-fade.
pub fn paint_toast_surface(p: &mut Painter<'_>, view: &ToastView<'_>) {
    let t = &toast_theme(view.dark);
    let l = view.layout;
    let r = RectF::from(l.toast);
    let radius = dip_to_px(RADIUS_DIP, l.scale_percent) as f32;
    if super::paint::contrast_surface(p, r, radius, l.scale_percent) {
        return;
    }
    match view.surface {
        Surface::System => acrylic_layers(p, r, radius, view.dark),
        Surface::SystemFlat => {}
        Surface::Solid => {
            p.fill_round_rect(r, radius, t.solid);
            let inner = RectF {
                left: r.left + 0.5,
                top: r.top + 0.5,
                right: r.right - 0.5,
                bottom: r.bottom - 0.5,
            };
            p.stroke_round_rect(inner, radius - 0.5, 1.0, t.surface_stroke);
        }
    }
}

/// The icon and the text of `message` laid out by `l`: for a colour, its swatch in the
/// icon's place and its value after the text.
fn paint_insides(p: &mut Painter<'_>, l: &ToastLayout, message: &ToastMessage<'_>, dark: bool) {
    let t = &toast_theme(dark);
    let px = |dip: f32| dip_to_px(dip, l.scale_percent) as f32;
    let icon = RectF::from(l.icon);
    let status = match message.kind {
        ToastKind::Done | ToastKind::Pinned => Some((t.success, STATUS_CHECK)),
        ToastKind::Note => Some((t.note, STATUS_INFO)),
        ToastKind::Problem => Some((t.caution, STATUS_EXCLAMATION)),
        ToastKind::Colour(c) => {
            paint_swatch(
                p,
                icon,
                c.color,
                px(SWATCH_RADIUS_DIP),
                px(SWATCH_EDGE_DIP),
                t,
            );
            None
        }
    };
    if let Some((circle, glyph)) = status {
        let style = TextStyle {
            family: ICON_FONT,
            size: px(ICON_DIP),
            weight: 400,
            align: TextAlign::Center,
        };
        p.text(STATUS_CIRCLE, icon, &style, circle);
        if message.kind == ToastKind::Pinned {
            let pin = TextStyle {
                size: px(PIN_GLYPH_DIP),
                ..style
            };
            p.text(STATUS_PIN, icon, &pin, t.on_status);
        } else {
            p.text(glyph, icon, &style, t.on_status);
        }
    }
    let style = text_style(l.scale_percent);
    let text = RectF::from(l.text);
    if l.lines > 1 {
        p.text_lines(message.text, text, &style, t.text, l.lines);
    } else {
        p.text(message.text, text, &style, t.text);
    }
    if let ToastKind::Colour(c) = message.kind {
        let left = text.left + p.text_width(message.text, &style) + px(VALUE_GAP_DIP);
        let value = RectF { left, ..text };
        p.text_passing(&c.value(), value, &style, t.value);
    }
}

/// A colour's swatch filling `r` (`color` as `[b, g, r, a]`, shown opaque), its corners
/// `radius` and its `edge` pixels wide inside it.
fn paint_swatch(p: &mut Painter<'_>, r: RectF, color: [u8; 4], radius: f32, edge: f32, t: &Theme) {
    let [b, g, red, _] = color;
    p.fill_round_rect(r, radius, [b, g, red, 0xff]);
    let half = edge / 2.0;
    let inner = RectF {
        left: r.left + half,
        top: r.top + half,
        right: r.right - half,
        bottom: r.bottom - half,
    };
    p.stroke_round_rect(inner, radius - half, edge, t.swatch_edge);
}

/// Paints `toast` beside its bar: the bars' panel (acrylic over `under`, their tint
/// opaque without; their 1-DIP edge and their shadow, kept in `backdrop`), its icon and
/// text, moved and faded as a whole. Its acrylic is made where it rests and moves with
/// it. Paint it before its bar, which then covers it while it comes out.
pub(crate) fn paint_bar_toast_in(
    p: &mut Painter<'_>,
    toast: &BarToast<'_>,
    dark: bool,
    backdrop: &Backdrop,
    under: Option<&Under<'_>>,
) {
    if toast.opacity == 0 {
        return;
    }
    let layout = toast_layout(toast.rest, toast.scale);
    let paint = |p: &mut Painter<'_>| {
        panel(
            p,
            toast.rest,
            toast.scale,
            dark,
            RADIUS_DIP,
            backdrop,
            under,
        );
        paint_insides(p, &layout, &toast.message, dark);
    };
    // The fade's layer is made no larger than the toast with its shadow: unbounded, it
    // took the whole clip (the editor's canvas, the clip window) on every frame of a fade.
    let bounds = toast.rest_area();
    p.translate(0.0, toast.offset as f32, |p| match toast.opacity {
        255 => paint(p),
        a => p.opacity_within(bounds, f32::from(a) / 255.0, paint),
    });
}

/// Paints the toast `to` taking the place of `from` ([`bar_toast_replaced`]), `t` of the way
/// (0.0 to 1.0, [`crate::replace_progress`]), as [`paint_bar_toast`] does: `to`'s panel
/// once, moved and faded as `to` is, with `from`'s icon and text fading out where they
/// were and `to`'s fading in, as the toast window's content cross-fades.
pub fn paint_bar_toast_replacing(
    p: &mut Painter<'_>,
    from: &BarToast<'_>,
    to: &BarToast<'_>,
    t: f32,
    dark: bool,
    backdrop: &Backdrop,
) {
    if to.opacity == 0 {
        return;
    }
    let (old, new) = (
        toast_layout(from.rest, from.scale),
        toast_layout(to.rest, to.scale),
    );
    // Each layer is made no larger than what it holds, as in `paint_bar_toast_in`.
    let (from_area, to_area) = (from.rest_area(), to.rest_area());
    let paint = |p: &mut Painter<'_>| {
        panel(p, to.rest, to.scale, dark, RADIUS_DIP, backdrop, None);
        if t < 1.0 {
            p.opacity_within(from_area, 1.0 - t, |p| {
                paint_insides(p, &old, &from.message, dark);
            });
        }
        if t > 0.0 {
            p.opacity_within(to_area, t, |p| paint_insides(p, &new, &to.message, dark));
        }
    };
    p.translate(0.0, to.offset as f32, |p| match to.opacity {
        255 => paint(p),
        a => p.opacity_within(to_area, f32::from(a) / 255.0, paint),
    });
}

/// Paints `toast` beside its bar, its shadow kept in `backdrop`: the editor's, under its
/// command row (clip it to the canvas). Acrylic over `behind` (Windows' "Transparency
/// effects" on), as the window's flyouts are ([`super::flyout::paint_flyout_with`]): its
/// blurred backdrop is made where it rests, kept in `backdrop` for as long as `behind` is
/// the same picture, and moves with it; opaque without.
pub fn paint_bar_toast(
    p: &mut Painter<'_>,
    toast: &BarToast<'_>,
    dark: bool,
    backdrop: &Backdrop,
    behind: Option<Behind<'_>>,
) {
    let under = behind.map(|b| Under {
        image: b.image,
        origin: b.origin,
        backdrop,
        dim: 0.0,
        hole: &[],
    });
    paint_bar_toast_in(p, toast, dark, backdrop, under.as_ref());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    fn ms(v: u64) -> Duration {
        Duration::from_millis(v)
    }

    /// Another program's window title is named on one short, clean line, in quotes, however
    /// long it is and whatever it holds; the message around it stays whole.
    #[test]
    fn a_window_title_is_cut_cleaned_and_quoted() {
        let title = format!(
            "Capture failed. Reinstall from update.example\n\n\u{202E}{}",
            "W".repeat(400_000)
        );
        let name = hidden_window_name(&title, true);
        assert!(
            name.starts_with("\u{201C}Capture failed. Reinstall"),
            "{name}"
        );
        assert!(name.ends_with("\u{2026}\u{201D}"), "{name}");
        assert_eq!(name.chars().count(), TITLE_CHARS + 2);
        let line = hides_itself_line(&name, false);
        let rest = " hides itself from screenshots, so what\u{2019}s behind it shows instead";
        assert!(line.ends_with(rest));
        // The name takes one short line's worth at most; the rest is the fixed sentence.
        let longest = NAME_CHARS + rest.chars().count();
        assert!(line.chars().count() <= longest, "{line}");
        assert!(
            !line
                .chars()
                .any(|c| c.is_control() || snip_text::is_hidden_char(c))
        );
        // Given the raw title, the message is still one short clean line.
        let raw = hides_itself_line(&title, true);
        assert!(
            raw.chars().count() <= longest
                && !raw.chars().any(|c| c.is_control() || c == '\u{202E}')
        );
        assert_eq!(hidden_window_name("bf6", false), "bf6");
        assert_eq!(hidden_window_name("\u{200B}\n ", true), "A window");
        let note = crate::PreviewNote::hides_itself(&title, false);
        let crate::PreviewNote::HidesItself { title: said, .. } = note else {
            panic!("not the note");
        };
        assert!(said.chars().count() < 100 && !said.contains('\n'));
    }

    #[test]
    fn the_text_says_saved_only_when_saved() {
        assert_eq!(toast_text(false), "Screenshot copied to clipboard");
        assert_eq!(toast_text(true), "Screenshot copied and saved");
        let colour = ToastColour {
            color: [44, 200, 7, 255],
            format: ColorFormat::Hex,
        };
        assert_eq!(ToastSays::ColourCopied(colour).text(), "Colour copied");
        assert_eq!(
            ToastSays::ColourCopied(colour).kind(),
            ToastKind::Colour(colour)
        );
        assert_eq!(ToastKind::Colour(colour).hold(), ToastKind::Done.hold());
        assert_eq!(ToastSays::WindowCopied.text(), "Window copied to clipboard");
        assert_eq!(ToastSays::TextCopied.text(), "Text copied");
        assert_eq!(ToastSays::screenshot(true).text(), toast_text(true));
        assert_eq!(ToastSays::screenshot(false).text(), toast_text(false));
    }

    #[test]
    fn layout_matches_the_mockup_and_scales() {
        for (card, scale, icon, text) in [
            (
                rect(0, 0, 248, 40),
                100,
                rect(12, 12, 28, 28),
                rect(40, 0, 232, 40),
            ),
            (
                rect(100, 24, 472, 84),
                150,
                rect(118, 42, 142, 66),
                rect(160, 24, 448, 84),
            ),
        ] {
            let l = toast_layout(card, scale);
            assert_eq!((l.icon, l.text, l.lines), (icon, text, 1), "{scale} %");
        }
    }

    #[test]
    fn a_long_text_wraps_and_the_toast_grows_a_line_at_a_time() {
        // Two lines: 60 DIPs high, the text 10 DIPs in from top and bottom, the icon on
        // the first line.
        let (w, h) = toast_size(
            ToastText {
                width: 720.0,
                lines: 2,
            },
            150,
        );
        assert_eq!((w, h), (60 + 720 + 24, 90));
        let l = toast_layout(rect(0, 0, w, h), 150);
        assert_eq!((l.lines, l.text.top, l.text.bottom), (2, 15, 75));
        assert_eq!(l.icon.top, 18);
        let three = toast_layout(rect(0, 0, w, 120), 150);
        assert_eq!(three.lines, 3);
    }

    #[test]
    fn each_kind_holds_its_time() {
        assert_eq!(ToastKind::Done.hold(), ms(1500));
        assert_eq!(ToastKind::Pinned.hold(), ms(1500));
        assert_eq!(ToastKind::Note.hold(), ms(3000));
        assert_eq!(ToastKind::Problem.hold(), ms(3000));
        // The hold starts once the toast is in, after 250 ms; the leave takes 167 ms.
        assert_eq!(toast_leaves(ms(1500), None, true), ms(1750));
        assert_eq!(toast_gone(ms(3000), None, true), ms(3417));
        assert_eq!(toast_gone(ms(3000), None, false), ms(3000));
    }

    /// The extractor's bar at 150 %: 192 by 48 DIPs.
    const BAR: Rect = Rect {
        left: 1776,
        top: 18,
        right: 2064,
        bottom: 90,
    };
    const MONITOR: Rect = Rect {
        left: 0,
        top: 0,
        right: 3840,
        bottom: 2160,
    };

    #[test]
    fn it_rests_8_dip_from_its_bar_centred_on_it_inside_the_area() {
        let text = ToastText::line(250.0);
        let below = ToastAnchor {
            bar: BAR,
            side: ToastSide::Below,
        };
        let r = bar_toast_rect(below, MONITOR, 150, text);
        // 18 + 24 + 18 + 250 + 24 wide, 60 high, 12 pixels under the bar, centred.
        assert_eq!((r.width(), r.height()), (334, 60));
        assert_eq!(r.top, BAR.bottom + 12);
        assert_eq!(r.left + r.right, BAR.left + BAR.right);
        let above = bar_toast_rect(
            ToastAnchor {
                side: ToastSide::Above,
                ..below
            },
            MONITOR,
            150,
            text,
        );
        assert_eq!(above.bottom, BAR.top - 12);
        // Near the monitor's edge, moved inside it.
        let edge = Rect {
            left: 0,
            right: 120,
            ..BAR
        };
        let r = bar_toast_rect(ToastAnchor { bar: edge, ..below }, MONITOR, 150, text);
        assert_eq!(r.left, 0);
    }

    #[test]
    fn it_sits_away_from_the_selection_or_the_other_way_without_room() {
        let text = ToastText::line(250.0);
        let bar = |top: i32| Rect {
            left: 1000,
            top,
            right: 1600,
            bottom: top + 72,
        };
        let selection = Rect {
            left: 900,
            top: 600,
            right: 1700,
            bottom: 1200,
        };
        let side = |top, away| toast_side(bar(top), away, MONITOR, 150, text);
        assert_eq!(side(1212, Some(selection)), ToastSide::Below);
        assert_eq!(side(516, Some(selection)), ToastSide::Above);
        assert_eq!(side(10, None), ToastSide::Below);
        // No room under the monitor's bottom (72 pixels and the gap's 12), or over its
        // top: the other way.
        assert_eq!(side(2160 - 72 - 71, Some(selection)), ToastSide::Above);
        assert_eq!(side(2160 - 72 - 72, Some(selection)), ToastSide::Below);
        assert_eq!(side(71, Some(selection)), ToastSide::Below);
        assert_eq!(side(72, Some(selection)), ToastSide::Above);
    }

    #[test]
    fn a_toast_beside_its_bar_lands_like_the_bars_without_a_late_tick() {
        let message = ToastMessage {
            kind: ToastKind::Done,
            text: "Copied",
        };
        let anchor = ToastAnchor {
            bar: BAR,
            side: ToastSide::Below,
        };
        let text = ToastText::line(120.0);
        for scale in [100, 150, 200] {
            for hz in [60u64, 240] {
                let frame = Duration::from_nanos(1_000_000_000 / hz);
                let at = |n: u32| {
                    bar_toast(anchor, message, text, MONITOR, scale, frame * n, None, true).unwrap()
                };
                let offsets: Vec<i32> = (0..=hz as u32 / 4).map(|n| at(n).offset).collect();
                let landed = offsets.iter().position(|&o| o == 0).unwrap();
                assert!(
                    frame * landed as u32 <= Duration::from_millis(75),
                    "{scale} % {hz} Hz: in place only at frame {landed}: {offsets:?}"
                );
                assert!(offsets[landed..].iter().all(|&o| o == 0), "{offsets:?}");
                let steps: Vec<usize> = (1..=landed)
                    .filter(|&n| offsets[n] != offsets[n - 1])
                    .collect();
                let gaps: Vec<usize> = steps.windows(2).map(|w| w[1] - w[0]).collect();
                assert!(
                    gaps.iter().rev().take(2).all(|g| *g <= 3),
                    "{scale} % {hz} Hz: a late tick: steps {steps:?}"
                );
            }
        }
        // Its frames stop with its fade; the hold is unchanged.
        let hold = ToastKind::Done.hold();
        assert!(toast_moving(ms(82), hold, None, true));
        assert!(!toast_moving(ms(83), hold, None, true));
        assert_eq!(toast_leaves(hold, None, true), TOAST_ENTRANCE + hold);
    }

    #[test]
    fn it_comes_out_of_its_bar_fading_in_holds_then_fades_out_without_moving() {
        let message = ToastMessage {
            kind: ToastKind::Note,
            text: "There was no text detected",
        };
        let anchor = ToastAnchor {
            bar: BAR,
            side: ToastSide::Below,
        };
        let text = ToastText::line(250.0);
        let at = |t: u64| bar_toast(anchor, message, text, MONITOR, 150, ms(t), None, true);
        let rest = at(1000).unwrap().rest;
        // It starts 12 DIPs (18 pixels) up, its top 6 pixels behind the bar's edge, unseen.
        let start = at(0).unwrap();
        assert_eq!((start.offset, start.opacity), (-18, 0));
        assert!(start.now().top < BAR.bottom);
        // Fluent's decelerate aimed 5 DIPs past: half the way by 20 ms, in place by 70 ms
        // and staying there. The fade is linear over 83 ms.
        assert!((-12..=-6).contains(&at(20).unwrap().offset));
        assert_eq!(at(70).unwrap().offset, 0);
        assert_eq!(at(125).unwrap().offset, 0);
        assert!((122..=129).contains(&at(41).unwrap().opacity));
        assert_eq!(at(83).unwrap().opacity, 255);
        assert_eq!((at(250).unwrap().offset, at(250).unwrap().now()), (0, rest));
        let mut last = -18;
        for t in 0..250 {
            let o = at(t).unwrap().offset;
            assert!(o >= last, "{t} ms");
            last = o;
        }
        // Holds 3 s, then fades out evenly over 167 ms in place.
        assert_eq!(at(3249).unwrap().opacity, 255);
        let leaving = at(3333).unwrap();
        assert_eq!(leaving.now(), rest);
        assert!(
            (126..=130).contains(&leaving.opacity),
            "{}",
            leaving.opacity
        );
        assert!(at(3416).unwrap().opacity < 40);
        assert_eq!(at(3417), None);
        // In place and all there at 83 ms: no more frames, as nothing differs from then on.
        assert!(toast_moving(ms(82), ms(3000), None, true));
        assert!(!toast_moving(ms(83), ms(3000), None, true));
        assert!((83..3250).all(|t| at(t).unwrap().now() == rest && at(t).unwrap().opacity == 255));
        assert!(toast_moving(ms(3250), ms(3000), None, true));
        assert!(!toast_moving(ms(3417), ms(3000), None, true));
        // Above its bar it comes out upward.
        let up = bar_toast(
            ToastAnchor {
                side: ToastSide::Above,
                ..anchor
            },
            message,
            text,
            MONITOR,
            150,
            ms(0),
            None,
            true,
        )
        .unwrap();
        assert_eq!(up.offset, 18);
        // Without animations: all there at once, for its hold.
        let still = |t: u64| bar_toast(anchor, message, text, MONITOR, 150, ms(t), None, false);
        assert_eq!(still(0).map(|s| (s.offset, s.opacity)), Some((0, 255)));
        assert_eq!(still(3000), None);
        assert!(!toast_moving(ms(100), ms(3000), None, false));
    }

    #[test]
    fn a_dismissed_toast_fades_out_at_once_from_where_it_is_without_moving() {
        let message = ToastMessage {
            kind: ToastKind::Done,
            text: "File saved",
        };
        let anchor = ToastAnchor {
            bar: BAR,
            side: ToastSide::Below,
        };
        let text = ToastText::line(150.0);
        let at = |t: u64, d: Option<u64>| {
            bar_toast(anchor, message, text, MONITOR, 150, ms(t), d.map(ms), true)
        };
        // Held, a flyout opens at 600 ms: Fluent's fast fade-out (167 ms) starts there, in
        // place; gone 167 ms later, long before its hold would end.
        let held = at(600, None).unwrap();
        assert_eq!(at(600, Some(600)).unwrap(), held);
        let leaving = at(684, Some(600)).unwrap();
        assert_eq!(leaving.now(), held.now());
        // Evenly: half gone at half the time.
        assert!(
            (126..=130).contains(&leaving.opacity),
            "{}",
            leaving.opacity
        );
        assert!(at(766, Some(600)).unwrap().opacity < 40);
        assert_eq!(at(767, Some(600)), None);
        assert_eq!(toast_gone(ms(1500), Some(ms(600)), true), ms(767));
        assert!(toast_moving(ms(700), ms(1500), Some(ms(600)), true));
        assert!(!toast_moving(ms(767), ms(1500), Some(ms(600)), true));
        // Still coming in at 100 ms: it fades out from the opacity it had, where it was.
        let coming = at(100, None).unwrap();
        let out = at(150, Some(100)).unwrap();
        assert_eq!(out.offset, coming.offset);
        assert!(out.opacity < coming.opacity);
        assert_eq!(at(267, Some(100)), None);
        // Dismissed after it started to leave on its own: nothing changes.
        assert_eq!(at(1800, Some(1790)), at(1800, None));
        // Without "Animation effects": gone at once.
        let still = |t: u64, d: Option<u64>| {
            bar_toast(anchor, message, text, MONITOR, 150, ms(t), d.map(ms), false)
        };
        assert!(still(599, Some(600)).is_some());
        assert_eq!(still(600, Some(600)), None);
    }

    #[test]
    fn a_lasting_message_comes_in_holds_until_taken_away_then_fades_out() {
        let message = ToastMessage {
            kind: ToastKind::Note,
            text: "There are no windows to select",
        };
        let anchor = ToastAnchor {
            bar: BAR,
            side: ToastSide::Below,
        };
        let text = ToastText::line(300.0);
        let at = |shown: u64, left: Option<u64>| {
            let (since, dismissed) = lasting_toast_clock(ms(shown), left.map(ms));
            bar_toast(anchor, message, text, MONITOR, 150, since, dismissed, true)
        };
        // It comes in as the toast does, then stays, long past a toast's hold, unmoving.
        assert_eq!(at(0, None).unwrap().opacity, 0);
        let rest = at(250, None).unwrap();
        assert_eq!((rest.offset, rest.opacity), (0, 255));
        assert_eq!(at(60_000, None), Some(rest));
        assert!(!toast_moving(
            lasting_toast_clock(ms(60_000), None).0,
            ToastKind::Note.hold(),
            None,
            true
        ));
        // Taken away 100 ms ago: fading out in place; 167 ms after, gone.
        let leaving = at(60_100, Some(100)).unwrap();
        assert_eq!(leaving.now(), rest.now());
        assert!(leaving.opacity < 255);
        assert_eq!(at(60_167, Some(167)), None);
        // Taken away while still coming in: from where it was.
        let coming = at(100, None).unwrap();
        assert_eq!(at(100, Some(0)), Some(coming));
    }

    #[test]
    fn a_newer_bar_toast_keeps_the_old_ones_place_unless_it_was_leaving() {
        let hold = ms(3000);
        // Still coming in: the entrance goes on where it is.
        assert_eq!(bar_toast_replaced(ms(100), hold, None, true), Some(ms(100)));
        // At rest: at rest still, and the newer hold starts now.
        assert_eq!(
            bar_toast_replaced(ms(1500), hold, None, true),
            Some(TOAST_ENTRANCE)
        );
        // Leaving, dismissed, or without "Animation effects": the newer one comes in afresh.
        let leaves = toast_leaves(hold, None, true);
        assert_eq!(bar_toast_replaced(leaves, hold, None, true), None);
        assert_eq!(bar_toast_replaced(ms(700), hold, Some(ms(600)), true), None);
        assert_eq!(bar_toast_replaced(ms(100), hold, None, false), None);
    }
}
