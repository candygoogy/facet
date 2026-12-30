//! The corner card shown after a capture: placement, picture, layout, hit
//! testing and painting. Everything but [`paint_preview`] is pure.
//!
//! The look is a picture card:
//! the capture on top, below it a status icon (built like a WinUI InfoBar's), two lines of
//! text and a close button, then Mark up and Share. A failed save offers Save elsewhere
//! in the accent colour followed by Mark up. Sizes are DIPs.
//!
//! A saved screen recording has the same card in a recording layout: its
//! thumbnail, "Screen recording saved", and Open, Copy, Share and the folder ("Open screen
//! recordings folder", an icon button with that tooltip) in one row.
//! A recording that ended with a message shows only the status, its title and its line. Colours are WinUI 3 (Fluent)
//! theme resources, named beside each, as `[b, g, r, a]` with straight alpha.
//!
//! The card's material is Windows' own (see [`Surface`]); the window code puts it behind.
//!
//! Its buttons press at once and blend into hover and back over 83 ms on decelerate
//! ([`PreviewLooks`]); a newer card that takes its place cross-fades the content over the
//! same 83 ms ([`paint_preview_replacing`]).

use std::time::{Duration, Instant};

use snip_geometry::{Bitmap, Point, Rect, RectF, Size, dip_to_px};

use super::ControlState;
use super::motion::Blend;
use super::paint::{acrylic_layers, mix};
use crate::easing::{decelerate, decelerate_inverse};
use crate::painter::{ICON_FONT, Painter, TextAlign, TextStyle, UI_FONT};
use crate::renderer::{Image, Renderer};
use snip_win::{SaveFailure, WinError, sum_rows_u16};

/// What the card tells besides showing the picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewNote {
    /// All went well.
    None,
    /// All went well, and Save as (Ctrl+S) saved it where the user chose; not an
    /// auto-save, so the line about automatic save would mislead.
    SavedAs,
    /// The picture is not on the clipboard.
    CopyFailed,
    /// Nor is it here, but nothing went wrong: something was copied after it, and stays.
    NewerCopy,
    /// Save as succeeded but the clipboard rejected the copy.
    SavedAfterCopyFailure,
    /// Save as succeeded and a newer clipboard item took precedence.
    SavedAfterNewerCopy,
    /// A save failed and the card offers "Save elsewhere".
    SaveFailed {
        /// What went wrong, in words. Logged; the card says Snipping Tool's sentences for
        /// `kind`.
        reason: String,
        /// Why, as the card tells it.
        kind: SaveFailure,
    },
    /// The picture is all black: probably protected content.
    MaybeProtected,
    /// Another program's window over the captured area hides itself from captures (its
    /// display affinity): the picture shows what is behind it, or black where it is.
    /// Made by [`PreviewNote::hides_itself`].
    HidesItself {
        /// The card's first line, naming the window.
        title: String,
        /// It shows black (`WDA_MONITOR`) rather than what is behind it.
        black: bool,
    },
    /// A screen recording was saved: the card shows its thumbnail and offers
    /// Open, Copy, Share and "Open screen recordings folder". With a warning (the recording
    /// stopped early, or has no sound) the card says it, with the caution mark, instead of
    /// "Screen recording saved"; the picture and the buttons stay, as the file exists.
    ClipSaved {
        /// What went wrong while it recorded, if anything.
        warning: Option<ClipWarning>,
        /// The clip is a temporary copy (auto-save off): it was copied, never saved, so the
        /// card offers Open, Copy and Share in one row.
        temporary: bool,
    },
    /// A recording ended with a message: its title and line, with no picture
    /// and no button.
    ClipMessage(ClipWarning),
}

impl PreviewNote {
    /// The note for the window `name` that hides itself from captures, showing black
    /// (`black`) or what is behind it.
    /// `name` is shaped first ([`crate::hidden_window_name`]); it is cut and cleaned again
    /// here as [`crate::hides_itself_line`] does.
    pub fn hides_itself(name: &str, black: bool) -> PreviewNote {
        let name = snip_text::one_line(name, super::toast::NAME_CHARS);
        PreviewNote::HidesItself {
            title: format!("{name} hides itself from screenshots"),
            black,
        }
    }
}

/// A recording's message, or what went wrong while a saved recording recorded: the card's
/// two lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClipWarning {
    /// The first line.
    pub title: &'static str,
    /// The second, wrapped.
    pub line: &'static str,
    /// How many lines `line` takes on the card (1 to 4): [`message_lines`]'s estimate
    /// until [`fit_clip_lines`] measures it at the card's scale.
    pub lines: u8,
}

impl ClipWarning {
    /// `title` and `line`, its lines estimated ([`message_lines`]).
    pub fn new(title: &'static str, line: &'static str) -> ClipWarning {
        ClipWarning {
            title,
            line,
            lines: message_lines(line),
        }
    }
}

/// Share keeps the card open. Every other action ends it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewAction {
    /// "Mark up", or a click on the card outside its buttons (as Snipping
    /// Tool's notification): open the picture in the editor.
    Open,
    /// The "Save elsewhere" button.
    SaveElsewhere,
    /// A recording's "Open screen recordings folder": the clip selected in Explorer.
    Folder,
    /// A recording's "Copy": the clip's file on the clipboard.
    Copy,
    /// Hand a completed screenshot or video to Windows.
    Share,
    /// Closed with its close button, or timed out.
    Dismissed,
}

/// What the card's surface is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Surface {
    /// Windows draws the material behind the window (DWM's transient-window backdrop,
    /// Desktop Acrylic), with the rounded corners, border and shadow. The card paints the
    /// capture bar's acrylic layers over it (luminosity and tint, Fluent's in-app acrylic),
    /// so it is as opaque as the bar and the backdrop gives only its blur.
    System,
    /// The same window with "Transparency effects" off: Windows draws its own solid colour
    /// instead of the material, and the card paints nothing under its content.
    SystemFlat,
    /// The card paints an opaque surface with rounded corners and a border itself, in
    /// Fluent's fallback colours: for Windows without the system backdrop, and pictures.
    Solid,
}

/// Card width, in DIPs.
const CARD_WIDTH_DIP: f32 = 360.0;
/// Distance from the right and bottom of the work area, in DIPs.
const EDGE_DIP: f32 = 12.0;
/// The picture: inset from the card's top, left and right edges, and height, in DIPs.
const MEDIA_INSET_DIP: f32 = 8.0;
const MEDIA_HEIGHT_DIP: f32 = 192.0;
/// The text row: space above it, padding left and right, gap between its parts, in DIPs.
const ROW_GAP_ABOVE_DIP: f32 = 12.0;
const ROW_LEFT_DIP: f32 = 16.0;
const ROW_RIGHT_DIP: f32 = 8.0;
const ROW_GAP_DIP: f32 = 12.0;
/// The status icon: size, and drop from the row's top, in DIPs.
const ICON_DIP: f32 = 16.0;
const ICON_DROP_DIP: f32 = 2.0;
/// One line of text (Body: 14 px on 20 px lines), in DIPs.
const LINE_DIP: f32 = 20.0;
const TEXT_SIZE_DIP: f32 = 14.0;
/// The close button: size, and how far it rises above the row's top, in DIPs.
const CLOSE_DIP: f32 = 32.0;
const CLOSE_RISE_DIP: f32 = 6.0;
/// The buttons: padding around them, height, gap between two, in DIPs.
const ACTIONS_PAD_DIP: f32 = 16.0;
const BUTTON_HEIGHT_DIP: f32 = 32.0;
const BUTTON_GAP_DIP: f32 = 8.0;
/// Corner radii, in DIPs: the card (OverlayCornerRadius), controls and the picture
/// (ControlCornerRadius).
const CARD_RADIUS_DIP: f32 = 8.0;
const CONTROL_RADIUS_DIP: f32 = 4.0;
/// Glyph sizes in DIPs: status icon and button glyph, close glyph; the space after a
/// button's glyph.
const GLYPH_DIP: f32 = 16.0;
const CLOSE_GLYPH_DIP: f32 = 12.0;
const GLYPH_GAP_DIP: f32 = 8.0;

/// Icon font glyphs: the InfoBar's filled circle and the marks drawn on it, Cancel, Edit.
const STATUS_CIRCLE: &str = "\u{F136}";
const STATUS_CHECK: &str = "\u{F13E}";
const STATUS_EXCLAMATION: &str = "\u{F13C}";
const CLOSE_GLYPH: &str = "\u{E711}";
const PEN_GLYPH: &str = "\u{E70F}";
/// The recording card's folder button: OpenFolderHorizontal, as the clip window's.
const FOLDER_GLYPH: &str = "\u{E838}";

/// Snipping Tool's `MarkupAndShareToast` says "Mark-up and share"; Facet shares nothing,
/// so the button says what it does.
pub const MARKUP_AND_SHARE: &str = "Mark up";
/// Not in Snipping Tool.
pub const SAVE_ELSEWHERE: &str = "Save elsewhere";
/// A saved recording's title (Snipping Tool's `ScreenRecordingSaved`), on the card and in
/// the Windows notification.
pub const CLIP_SAVED_TITLE: &str = "Screen recording saved";
/// Its line.
pub const CLIP_SAVED_LINE: &str =
    "Screen recordings are automatically saved to your Screen Recordings folder.";
/// A recording's title when auto-save is off and the clip was copied to the clipboard
/// instead: Snipping Tool's screenshot wording (`ToastFirstLine`) for a recording.
pub const CLIP_COPIED_TITLE: &str = "Screen recording copied to clipboard";
/// Its line: Snipping Tool's `ToastSecondLine`, and when the temporary copy goes.
pub const CLIP_COPIED_LINE: &str =
    "Automatic save is turned off. This copy is deleted after a day.";

/// A clip's title and line with no warning: saved (auto-save on), or copied.
pub fn clip_saved_lines(auto_save: bool) -> (&'static str, &'static str) {
    if auto_save {
        (CLIP_SAVED_TITLE, CLIP_SAVED_LINE)
    } else {
        (CLIP_COPIED_TITLE, CLIP_COPIED_LINE)
    }
}

/// A saved recording's buttons, on the card and in the Windows notification: Open...
pub const CLIP_OPEN: &str = "Open";
/// ...the folder with the clip selected...
pub const CLIP_FOLDER: &str = "Open screen recordings folder";
/// ...and the file on the clipboard.
pub const CLIP_COPY: &str = "Copy";
/// The most lines a recording's message takes.
const MAX_MESSAGE_LINES: u8 = 4;
/// Characters a line of the message holds at least (Segoe UI at 14 DIPs in the text's 264
/// DIPs holds 40 to 42, as the pictures of all of Core's messages showed).
const MESSAGE_LINE_CHARS: usize = 40;
/// Snipping Tool's `ToastImageDescription`: what the notification's picture is.
pub const PICTURE_DESCRIPTION: &str = "Captured screen area";
/// The close button's name for Narrator: Snipping Tool's close button
/// (`CloseScreenshotOverlayToolbarAutomationName`).
pub const CLOSE_NAME: &str = "Close";

/// The status icon's kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    /// A check on SystemFillColorSuccess.
    Success,
    /// An exclamation mark on SystemFillColorCaution.
    Caution,
}

/// The card's words.
struct Content<'a> {
    status: Status,
    title: &'a str,
    message: &'a str,
    /// How many lines the message takes (its room; longer text ends with "…").
    message_lines: u8,
}

/// The second line after a capture that went well, by whether auto-save was on.
fn saved_line(auto_save: bool) -> &'static str {
    if auto_save {
        // Snipping Tool's `AutoSaveToastSecondLine`.
        "Automatically saved to screenshots folder."
    } else {
        // Snipping Tool's `ToastSecondLine`.
        "Automatic save is turned off."
    }
}

/// A failed auto-save's title, message and the message's lines, by why it failed:
/// Snipping Tool's screenshot texts. Only the texts differ; the card is the same.
fn save_failed_lines(kind: SaveFailure) -> (&'static str, &'static str, u8) {
    match kind {
        // `AutoSaveErrorPictureFolderNotFoundTitle`, `...Message`.
        SaveFailure::FolderMissing => (
            "Can\u{2019}t find your screenshots folder",
            "Your screenshot wasn\u{2019}t saved, check your automatic save folder preferences in \
             app settings.",
            3,
        ),
        // `AutoSaveScreenShotErrorAccessDeniedTitle`, `AutoSaveErrorAccessDeniedMessage`.
        SaveFailure::NoPermission => (
            "Can\u{2019}t save to screenshots folder",
            "You don\u{2019}t have permission to save to this folder. For help, contact your \
             admin or support person.",
            3,
        ),
        // `AutoSaveScreenshotErrorDiskSpaceTitle`, `AutoSaveErrorDiskSpaceMessage`.
        SaveFailure::DiskFull => (
            "Couldn\u{2019}t automatically save screenshot",
            "Free up some disk space, then try again.",
            1,
        ),
        SaveFailure::AlreadyExists => (
            "Couldn\u{2019}t automatically save screenshot",
            "Another file already has that name. Choose another name.",
            2,
        ),
        // `AutoSaveScreenshotErrorGeneralTitle`, `AutoSaveErrorGeneralMessage`.
        SaveFailure::Other => (
            "Couldn\u{2019}t automatically save screenshot",
            "Wait a bit, then try again.",
            2,
        ),
    }
}

fn content(note: &PreviewNote, auto_save: bool) -> Content<'_> {
    let copy_message = match note {
        PreviewNote::SavedAs
        | PreviewNote::SavedAfterCopyFailure
        | PreviewNote::SavedAfterNewerCopy => "Saved where you chose.",
        _ => saved_line(auto_save),
    };
    match note {
        // Snipping Tool's `ToastFirstLine`.
        PreviewNote::None | PreviewNote::SavedAs => Content {
            status: Status::Success,
            title: "Screenshot copied to clipboard",
            message: copy_message,
            message_lines: 1,
        },
        // Snipping Tool's `ErrorCopyToClipboard`.
        PreviewNote::CopyFailed | PreviewNote::SavedAfterCopyFailure => Content {
            status: Status::Caution,
            title: "Couldn\u{2019}t copy that image",
            message: copy_message,
            message_lines: 1,
        },
        PreviewNote::NewerCopy | PreviewNote::SavedAfterNewerCopy => Content {
            status: Status::Success,
            title: "Screenshot taken",
            message: copy_message,
            message_lines: 1,
        },
        PreviewNote::SaveFailed { kind, .. } => {
            // A user-chosen path need not be the automatic screenshots folder.
            let kind = if !auto_save && *kind == SaveFailure::FolderMissing {
                SaveFailure::Other
            } else {
                *kind
            };
            let (title, message, message_lines) = save_failed_lines(kind);
            Content {
                status: Status::Caution,
                title: if auto_save {
                    title
                } else {
                    "Couldn\u{2019}t save that image"
                },
                message,
                message_lines,
            }
        }
        // The sheet's `CaptureBlockedToast*` lines are for a capture Snipping Tool
        // refuses; here the capture was made and came out black.
        PreviewNote::MaybeProtected => Content {
            status: Status::Caution,
            title: "Screenshot copied to clipboard",
            message: "This area may be protected and came out black.",
            message_lines: 2,
        },
        PreviewNote::HidesItself { title, black } => Content {
            status: Status::Caution,
            title,
            message: if *black {
                "It shows black."
            } else {
                "What was behind it was captured instead."
            },
            message_lines: 2,
        },
        PreviewNote::ClipSaved { warning: None, .. } => {
            let (title, message) = clip_saved_lines(auto_save);
            Content {
                status: Status::Success,
                title,
                message,
                message_lines: 2,
            }
        }
        PreviewNote::ClipSaved {
            warning: Some(w), ..
        }
        | PreviewNote::ClipMessage(w) => Content {
            status: Status::Caution,
            title: w.title,
            message: w.line,
            message_lines: w.lines.clamp(1, MAX_MESSAGE_LINES),
        },
    }
}

/// An estimate of how many lines a recording's message `line` takes on the card, at most
/// [`MAX_MESSAGE_LINES`] (longer text ends with "…"): what a card shows with when it cannot
/// be measured ([`fit_clip_lines`]).
pub fn message_lines(line: &str) -> u8 {
    let lines = line.chars().count().div_ceil(MESSAGE_LINE_CHARS);
    u8::try_from(lines.clamp(1, usize::from(MAX_MESSAGE_LINES))).unwrap_or(MAX_MESSAGE_LINES)
}

/// Whether the card for `note` has a picture.
fn has_media(note: &PreviewNote) -> bool {
    !matches!(note, PreviewNote::ClipMessage { .. })
}

/// How many rows of buttons the card for `note` has.
fn button_rows(note: &PreviewNote) -> u8 {
    match note {
        PreviewNote::ClipMessage { .. } => 0,
        // Open, Copy and the icon buttons share one row.
        _ => 1,
    }
}

/// The card's two lines for `note`, by whether auto-save was on: the Windows notification
/// says the same.
pub fn preview_lines(note: &PreviewNote, auto_save: bool) -> (&str, &str) {
    let c = content(note, auto_save);
    (c.title, c.message)
}

/// What Narrator says when the card for `note` appears, by whether auto-save was on: its
/// two lines as one text, a full stop between them unless the first ends with one.
pub fn preview_announcement(note: &PreviewNote, auto_save: bool) -> String {
    let (title, message) = preview_lines(note, auto_save);
    if title.ends_with(['.', '!', '?']) {
        format!("{title} {message}")
    } else {
        format!("{title}. {message}")
    }
}

/// The card's height in DIPs: picture, text row, buttons.
fn card_height_dip(note: &PreviewNote) -> f32 {
    height_dip(
        has_media(note),
        content(note, true).message_lines,
        button_rows(note),
    )
}

/// The height of a card with or without a picture, `lines` lines under its title and
/// `rows` rows of buttons, in DIPs.
fn height_dip(media: bool, lines: u8, rows: u8) -> f32 {
    let (lines, rows) = (f32::from(lines), f32::from(rows));
    let actions = if rows > 0.0 {
        ACTIONS_PAD_DIP * 2.0 + BUTTON_HEIGHT_DIP * rows + BUTTON_GAP_DIP * (rows - 1.0)
    } else {
        ACTIONS_PAD_DIP
    };
    text_top_dip(media) + LINE_DIP * (1.0 + lines) + actions
}

/// Where the tallest card goes ([`preview_rect`] of a saved recording with a warning of
/// [`MAX_MESSAGE_LINES`] lines), so a window made for it needs no larger buffers later.
pub fn tallest_preview_rect(work_area: Rect, scale_percent: u32) -> Rect {
    card_rect(
        work_area,
        scale_percent,
        height_dip(true, MAX_MESSAGE_LINES, 1),
    )
}

/// The top of the text row, from the card's top, in DIPs: under the picture, or at the
/// buttons' padding from the top when there is none.
fn text_top_dip(media: bool) -> f32 {
    if media {
        MEDIA_INSET_DIP + MEDIA_HEIGHT_DIP + ROW_GAP_ABOVE_DIP
    } else {
        ACTIONS_PAD_DIP
    }
}

/// Where the card for `note` goes: 360 DIPs wide, 12 DIPs from the right and bottom of
/// `work_area`, in physical pixels at `scale_percent`.
pub fn preview_rect(work_area: Rect, scale_percent: u32, note: &PreviewNote) -> Rect {
    card_rect(work_area, scale_percent, card_height_dip(note))
}

/// A card `height_dip` DIPs tall where [`preview_rect`] puts cards.
fn card_rect(work_area: Rect, scale_percent: u32, height_dip: f32) -> Rect {
    let px = |dip| dip_to_px(dip, scale_percent);
    let right = work_area.right - px(EDGE_DIP);
    let bottom = work_area.bottom - px(EDGE_DIP);
    Rect {
        left: right - px(CARD_WIDTH_DIP),
        top: bottom - px(height_dip),
        right,
        bottom,
    }
}

/// Gives a recording's message or warning in `note` the lines its line takes at
/// `scale_percent` with `renderer`'s fonts (at most [`MAX_MESSAGE_LINES`]), before the card
/// is placed: the font's size is rounded to whole pixels, so a line that fits two lines at
/// one scale may need three at another. Other notes are left alone, with no work.
pub fn fit_clip_lines(
    renderer: &Renderer,
    note: &mut PreviewNote,
    scale_percent: u32,
) -> Result<(), WinError> {
    let (PreviewNote::ClipMessage(w)
    | PreviewNote::ClipSaved {
        warning: Some(w), ..
    }) = note
    else {
        return Ok(());
    };
    // The room is the same with a picture and without.
    let card = Rect {
        left: 0,
        top: 0,
        right: dip_to_px(CARD_WIDTH_DIP, scale_percent),
        bottom: 0,
    };
    let width = preview_layout(card, scale_percent, &PreviewNote::None)
        .message
        .width() as f32;
    w.lines = renderer.wrapped_lines(
        w.line,
        &text_style(scale_percent, 400),
        width,
        MAX_MESSAGE_LINES,
    )?;
    Ok(())
}

/// The card's text at `scale_percent` in `weight`: Body, 14 DIPs.
fn text_style(scale_percent: u32, weight: u16) -> TextStyle {
    TextStyle {
        family: UI_FONT,
        size: dip_to_px(TEXT_SIZE_DIP, scale_percent) as f32,
        weight,
        align: TextAlign::Start,
    }
}

/// Whether the card's text for `note` fits its room at `scale_percent`, as `p` measures
/// it: the title on one line and the second line on the lines it has, so neither ends
/// with "…".
pub fn preview_text_fits(p: &mut Painter<'_>, note: &PreviewNote, scale_percent: u32) -> bool {
    let px = |dip: f32| dip_to_px(dip, scale_percent);
    let card = Rect {
        left: 0,
        top: 0,
        right: px(CARD_WIDTH_DIP),
        bottom: px(card_height_dip(note)),
    };
    let l = preview_layout(card, scale_percent, note);
    let c = content(note, true);
    let style = |weight: u16| text_style(scale_percent, weight);
    // More lines than any card has: the count is the text's own.
    const ANY: u8 = 8;
    let title = p.wrapped_lines(c.title, &style(600), l.title.width() as f32, ANY);
    let message = p.wrapped_lines(c.message, &style(400), l.message.width() as f32, ANY);
    title <= 1 && message <= c.message_lines
}

/// `src` scaled down to fit in `max`, keeping its aspect ratio; never enlarged. Each new
/// pixel is the average of the pixels it covers. An empty `src` or `max` gives an empty
/// bitmap.
pub fn thumbnail(src: &Bitmap, max: Size) -> Bitmap {
    let all = Rect {
        left: 0,
        top: 0,
        right: i32::try_from(src.size.w).unwrap_or(0),
        bottom: i32::try_from(src.size.h).unwrap_or(0),
    };
    thumbnail_of(src, all, max)
}

/// Maximum source pixel count per output pixel for which the 54-bit ceiling reciprocal
/// `((s + count / 2) * ceil(2^54 / count)) >> 54` is algebraically exact for all `s <= 255 * count`.
const MAX_THUMB_RECIP_COUNT: u64 = 8_000_000;

/// Minimum source pixel area (`sw * sh`) before [`thumbnail_of`] fans output bands across
/// worker threads via [`snip_win::split`].
const THUMB_SPLIT_MIN_PIXELS: u64 = 512 * 1024;

#[inline]
fn thumb_recip(count: u64) -> Option<(u64, u64)> {
    if (1..=MAX_THUMB_RECIP_COUNT).contains(&count) {
        Some(((1u64 << 54).div_ceil(count), count / 2))
    } else {
        None
    }
}

#[inline]
fn thumb_avg_channel(sum: u64, count: u64, recip: Option<(u64, u64)>) -> u8 {
    let q = match recip {
        Some((r, half)) => ((sum + half) * r) >> 54,
        None => (sum + count / 2) / count,
    };
    u8::try_from(q).unwrap_or(u8::MAX)
}

/// Two consecutive output boxes take at most four source pixels per row.
/// Precompute the row offsets once. A one-column box uses its pixel twice.
#[cfg(target_arch = "x86_64")]
struct BoxPair {
    offset: usize,
    shuffle: [u8; 16],
}

#[cfg(target_arch = "x86_64")]
impl BoxPair {
    fn plan(spans: &[(usize, usize)], width: usize) -> Vec<Self> {
        spans
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| {
                // Shift the last load left when fewer than four pixels remain.
                let first = pair[0].0.min(width - 4);
                let mut shuffle = [0; 16];
                for (channels, &(x, end)) in shuffle.as_chunks_mut::<8>().0.iter_mut().zip(pair) {
                    for (c, samples) in channels.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                        samples[0] = ((x - first) * 4 + c) as u8;
                        samples[1] = ((end - 1 - first) * 4 + c) as u8;
                    }
                }
                Self {
                    offset: first * 4,
                    shuffle,
                }
            })
            .collect()
    }

    /// The caller checks for SSSE3. Each pair takes exactly 16 bytes from
    /// either source row and produces eight sums in separate 16-bit lanes.
    #[target_feature(enable = "ssse3")]
    unsafe fn draw(pairs: &[Self], top: &[u8], bottom: &[u8], out: &mut [u8]) -> usize {
        use std::arch::x86_64::{
            _mm_add_epi16, _mm_loadu_si128, _mm_maddubs_epi16, _mm_packus_epi16, _mm_set1_epi8,
            _mm_set1_epi16, _mm_shuffle_epi8, _mm_srli_epi16, _mm_storeu_si128,
        };
        let ones = _mm_set1_epi8(1);
        let bias = _mm_set1_epi16(2);
        let sum = |pair: &Self| {
            let at = pair.offset;
            let a = &top[at..at + 16];
            let b = &bottom[at..at + 16];
            // SAFETY: all three loads have 16 readable bytes and need no alignment.
            let (a, b, shuffle) = unsafe {
                (
                    _mm_loadu_si128(a.as_ptr().cast()),
                    _mm_loadu_si128(b.as_ptr().cast()),
                    _mm_loadu_si128(pair.shuffle.as_ptr().cast()),
                )
            };
            // Adjacent shuffled bytes are two samples of the same channel.
            // Their sum cannot saturate an i16. Average all four samples once.
            let t = _mm_maddubs_epi16(_mm_shuffle_epi8(a, shuffle), ones);
            let u = _mm_maddubs_epi16(_mm_shuffle_epi8(b, shuffle), ones);
            _mm_srli_epi16::<2>(_mm_add_epi16(_mm_add_epi16(t, u), bias))
        };
        let quads = pairs.as_chunks::<2>().0;
        for ([a, b], dst) in quads.iter().zip(out.as_chunks_mut::<16>().0) {
            let pixels = _mm_packus_epi16(sum(a), sum(b));
            // SAFETY: dst is one whole 16-byte output chunk.
            unsafe { _mm_storeu_si128(dst.as_mut_ptr().cast(), pixels) };
        }
        quads.len() * 4
    }
}

/// Every box covers one or two source pixels across and one or two down. Sampling
/// both ends twice for a one-pixel span keeps the usual round-to-nearest average.
fn small_boxes(spans: &[(usize, usize)], top: &[u8], bottom: &[u8], out: &mut [u8]) {
    const BYTES: u64 = 0x00ff_00ff_00ff_00ff;
    fn channels(pixel: [u8; 4]) -> u64 {
        // Spread the four channels over separate 16-bit lanes. Even the largest
        // rounded sum (4 * 255 + 2) fits without carrying into the next one.
        let word = u64::from(u32::from_ne_bytes(pixel));
        (word | (word << 24)) & BYTES
    }

    let top = top.as_chunks::<4>().0;
    let bottom = bottom.as_chunks::<4>().0;
    for (&(left, end), pixel) in spans.iter().zip(out.as_chunks_mut::<4>().0) {
        let right = end - 1;
        let sum = channels(top[left])
            + channels(top[right])
            + channels(bottom[left])
            + channels(bottom[right]);
        let rounded = ((sum + 0x0002_0002_0002_0002) >> 2) & BYTES;
        *pixel = ((rounded | (rounded >> 24)) as u32).to_ne_bytes();
    }
}

/// [`thumbnail`] of the part `part` of `src` (inside it), read in place: a 4K capture is
/// not copied first.
fn thumbnail_of(src: &Bitmap, part: Rect, max: Size) -> Bitmap {
    thumbnail_with_strip(src, part, None, max)
}

/// Fits a crop to a pin, taking its edited rows from one full-width strip.
/// Both rectangles use picture coordinates. An invalid strip gives an empty
/// bitmap so a missing edit never exposes the original underneath.
pub fn thumbnail_with_strip(
    src: &Bitmap,
    part: Rect,
    strip: Option<(Rect, &Bitmap)>,
    max: Size,
) -> Bitmap {
    let empty = || Bitmap::new(Size { w: 0, h: 0 });
    let (Ok(px0), Ok(py0)) = (usize::try_from(part.left), usize::try_from(part.top)) else {
        return empty();
    };
    let (sw, sh) = (u64::from(part.width()), u64::from(part.height()));
    let (mw, mh) = (u64::from(max.w), u64::from(max.h));
    let fits = px0 as u64 + sw <= u64::from(src.size.w) && py0 as u64 + sh <= u64::from(src.size.h);
    if sw == 0 || sh == 0 || mw == 0 || mh == 0 || !fits {
        return empty();
    }
    if let Some((area, pixels)) = strip
        && (area.left != part.left
            || area.right != part.right
            || area.top < part.top
            || area.bottom > part.bottom
            || area.is_empty()
            || area.size() != pixels.size
            || u64::from(area.width()) * u64::from(area.height()) * 4 != pixels.bgra.len() as u64)
    {
        return empty();
    }
    // Rounding can leave the short side unchanged even when the long side is too big.
    if sw <= mw && sh <= mh {
        let Some(mut out) = src.crop(part) else {
            return empty();
        };
        if let Some((area, pixels)) = strip {
            let at = (area.top - part.top) as usize * sw as usize * 4;
            out.bgra[at..at + pixels.bgra.len()].copy_from_slice(&pixels.bgra);
        }
        return out;
    }
    // The tighter of the two limits decides; the other side is rounded.
    let (dw, dh) = if mw * sh <= mh * sw {
        (mw, (sh * mw + sw / 2) / sw)
    } else {
        ((sw * mh + sh / 2) / sh, mh)
    };
    let (dw, dh) = (dw.max(1), dh.max(1));
    let size = Size {
        w: u32::try_from(dw).unwrap_or(1),
        h: u32::try_from(dh).unwrap_or(1),
    };
    let mut out = Bitmap::new(size);
    let stride = src.size.w as usize * 4;
    let row_len = sw as usize * 4;
    let out_stride = size.w as usize * 4;
    // The source span `[a, b)` covered by destination index `i` of `n`, over `len` pixels.
    let span = |i: u64, n: u64, len: u64| {
        let a = i * len / n;
        let b = ((i + 1) * len / n).max(a + 1);
        (a as usize, b as usize)
    };
    // Precompute column spans once: every output row shares the same horizontal partition, and
    // each span width is either `base_dx` or `base_dx + 1`, so each output row needs at most
    // two reciprocals instead of six `u64` divisions per output pixel.
    let x_spans: Vec<(usize, usize)> = (0..dw).map(|x| span(x, dw, sw)).collect();
    let base_dx = (sw / dw) as usize;
    // The `u16` path sums a pixel's columns (each at most 255 rows of 255) in 32 bits:
    // up to 66,051 of them fit. A wider span takes the 64-bit path.
    let narrow = (base_dx as u64 + 1) * 255 * 255 <= u64::from(u32::MAX);

    // Tall pins often need only a slight reduction. When no span exceeds two
    // pixels, skip the column buffers and division for each output pixel.
    let small = sw <= 2 * dw && sh <= 2 * dh && src.bgra.len() / stride >= py0 + sh as usize;
    #[cfg(target_arch = "x86_64")]
    let pairs = if small
        && dw >= 4
        && dh >= 16
        && sw * sh >= THUMB_SPLIT_MIN_PIXELS
        && std::arch::is_x86_feature_detected!("ssse3")
    {
        BoxPair::plan(&x_spans, sw as usize)
    } else {
        Vec::new()
    };
    let row_at = |y: usize| {
        let y = py0 + y;
        if let Some((area, bitmap)) = strip
            && (area.top as usize..area.bottom as usize).contains(&y)
        {
            let at = (y - area.top as usize) * row_len;
            return bitmap.bgra.get(at..at + row_len);
        }
        let start = y * stride + px0 * 4;
        src.bgra.get(start..start + row_len)
    };
    let render_band = |band: &mut [u8], first_y: usize| {
        if small {
            let row = |y| row_at(y).unwrap_or_default();
            for (dy, dest) in band.chunks_exact_mut(out_stride).enumerate() {
                let (y0, y1) = span((first_y + dy) as u64, dh, sh);
                let top = row(y0);
                let bottom = row(y1 - 1);
                #[cfg(target_arch = "x86_64")]
                if !pairs.is_empty() {
                    // SAFETY: a plan is built only when SSSE3 is available.
                    let n = unsafe { BoxPair::draw(&pairs, top, bottom, dest) };
                    small_boxes(&x_spans[n..], top, bottom, &mut dest[4 * n..]);
                    continue;
                }
                small_boxes(&x_spans, top, bottom, dest);
            }
            return;
        }

        let mut columns_u16 = vec![0u16; row_len];
        let mut columns_u32 = Vec::new();
        let mut row_ptrs: Vec<&[u8]> = Vec::new();

        for (dy, out_row) in band.chunks_exact_mut(out_stride).enumerate() {
            let y = first_y + dy;
            let (y0, y1) = span(y as u64, dh, sh);
            let ry = y1 - y0;
            row_ptrs.clear();
            for row in y0..y1 {
                if let Some(line) = row_at(row) {
                    row_ptrs.push(line);
                }
            }

            let c0 = (base_dx * ry) as u64;
            let c1 = ((base_dx + 1) * ry) as u64;
            let r0 = thumb_recip(c0);
            let r1 = thumb_recip(c1);

            if row_ptrs.len() <= 255 && narrow {
                sum_rows_u16(&row_ptrs, &mut columns_u16);
                for (&(x0, x1), dst) in x_spans
                    .iter()
                    .zip(out_row.as_chunks_mut::<4>().0.iter_mut())
                {
                    let mut sum = [0u32; 4];
                    for px in columns_u16[x0 * 4..x1 * 4].as_chunks::<4>().0 {
                        sum[0] += u32::from(px[0]);
                        sum[1] += u32::from(px[1]);
                        sum[2] += u32::from(px[2]);
                        sum[3] += u32::from(px[3]);
                    }
                    let dx = x1 - x0;
                    let (count, recip) = if dx == base_dx {
                        (c0, r0)
                    } else if dx == base_dx + 1 {
                        (c1, r1)
                    } else {
                        let c = (dx * ry) as u64;
                        (c, thumb_recip(c))
                    };
                    for (d, s) in dst.iter_mut().zip(sum) {
                        *d = thumb_avg_channel(u64::from(s), count, recip);
                    }
                }
            } else {
                columns_u32.resize(row_len, 0);
                columns_u32.fill(0);
                for chunk in row_ptrs.chunks(255) {
                    sum_rows_u16(chunk, &mut columns_u16);
                    for (acc, &v) in columns_u32.iter_mut().zip(&columns_u16) {
                        *acc += u32::from(v);
                    }
                }
                for (&(x0, x1), dst) in x_spans
                    .iter()
                    .zip(out_row.as_chunks_mut::<4>().0.iter_mut())
                {
                    let mut sum = [0u64; 4];
                    for px in columns_u32[x0 * 4..x1 * 4].as_chunks::<4>().0 {
                        sum[0] += u64::from(px[0]);
                        sum[1] += u64::from(px[1]);
                        sum[2] += u64::from(px[2]);
                        sum[3] += u64::from(px[3]);
                    }
                    let dx = x1 - x0;
                    let (count, recip) = if dx == base_dx {
                        (c0, r0)
                    } else if dx == base_dx + 1 {
                        (c1, r1)
                    } else {
                        let c = (dx * ry) as u64;
                        (c, thumb_recip(c))
                    };
                    for (d, s) in dst.iter_mut().zip(sum) {
                        *d = thumb_avg_channel(s, count, recip);
                    }
                }
            }
        }
    };

    if sw * sh < THUMB_SPLIT_MIN_PIXELS || dh < 16 {
        render_band(&mut out.bgra, 0);
    } else {
        let band_rows = (dh as usize).div_ceil(16).max(4);
        let bands: Vec<std::sync::Mutex<&mut [u8]>> = out
            .bgra
            .chunks_mut(out_stride * band_rows)
            .map(std::sync::Mutex::new)
            .collect();
        let whole = snip_win::split(bands.len(), &|i| {
            if let Ok(mut band) = bands[i].lock() {
                render_band(&mut band, i * band_rows);
            }
        });
        drop(bands);
        if !whole {
            // A task panicked and may have left its band unwritten: do all of it here, as before
            // the work was split, so the result is whole or the panic surfaces as it did.
            render_band(&mut out.bgra, 0);
        }
    }
    out
}

/// The picture for a room of `room`, as CSS's `object-fit: cover`: the largest centred
/// part of `src` with the room's aspect ratio, scaled down to the room (never enlarged;
/// [`paint_preview`] stretches a smaller one to fill). An empty `src` or `room` gives an
/// empty bitmap. It reads every pixel of that part (a few milliseconds for a 4K capture):
/// the card's window makes it on a worker thread.
pub fn cover(src: &Bitmap, room: Size) -> Bitmap {
    let (sw, sh) = (u64::from(src.size.w), u64::from(src.size.h));
    let (rw, rh) = (u64::from(room.w), u64::from(room.h));
    if sw == 0 || sh == 0 || rw == 0 || rh == 0 {
        return Bitmap::new(Size { w: 0, h: 0 });
    }
    let (cw, ch) = if sw * rh > sh * rw {
        // Wider than the room: the sides are cut.
        (((sh * rw + rh / 2) / rh).clamp(1, sw), sh)
    } else {
        (sw, ((sw * rh + rw / 2) / rw).clamp(1, sh))
    };
    let (left, top) = ((sw - cw) / 2, (sh - ch) / 2);
    let part = Rect {
        left: i32::try_from(left).unwrap_or(0),
        top: i32::try_from(top).unwrap_or(0),
        right: i32::try_from(left + cw).unwrap_or(i32::MAX),
        bottom: i32::try_from(top + ch).unwrap_or(i32::MAX),
    };
    thumbnail_of(src, part, room)
}

/// A button on the card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewButton {
    /// What a click gives.
    pub action: PreviewAction,
    /// Where it is.
    pub rect: Rect,
    /// An accent button (AccentButtonStyle); otherwise a standard one.
    pub accent: bool,
    /// Its label: what it shows, or with `icon_only` its tooltip. Its name for Narrator
    /// either way.
    pub label: &'static str,
    /// The icon font glyph before the label, if any.
    pub glyph: Option<&'static str>,
    /// It shows only its glyph, square, and `label` as a tooltip.
    pub icon_only: bool,
}

/// Where everything on the card is, in physical pixels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewLayout {
    /// The card.
    pub card: Rect,
    /// The picture. [`cover`] the capture to its size. Empty on a card without one.
    pub media: Rect,
    /// The status icon.
    pub icon: Rect,
    /// The first line.
    pub title: Rect,
    /// The second line, one or two lines high.
    pub message: Rect,
    /// The close button.
    pub close: Rect,
    /// The buttons at the bottom, row by row, left to right.
    pub buttons: Vec<PreviewButton>,
    /// What a click on the rest of the card gives.
    pub body: PreviewAction,
    /// The scale, in percent (100 = 96 DPI).
    pub scale_percent: u32,
}

impl PreviewLayout {
    /// What a click at `p` does: the close button dismisses, each button gives its action,
    /// the rest of the card gives [`PreviewLayout::body`]: it opens the editor or the clip
    /// (as Snipping Tool's notification; with auto-save off, the default, there is no
    /// file to show), or dismisses a message. `None` outside the card.
    pub fn hit(&self, p: Point) -> Option<PreviewAction> {
        if self.close.contains(p) {
            return Some(PreviewAction::Dismissed);
        }
        if let Some(b) = self.buttons.iter().find(|b| b.rect.contains(p)) {
            return Some(b.action);
        }
        self.card.contains(p).then_some(self.body)
    }

    /// The name Narrator gives what is at `p`: the close button ([`CLOSE_NAME`]) or a
    /// button's label; `None` on the rest of the card (the card itself) or outside it.
    pub fn name_at(&self, p: Point) -> Option<&'static str> {
        if self.close.contains(p) {
            return Some(CLOSE_NAME);
        }
        self.buttons
            .iter()
            .find(|b| b.rect.contains(p))
            .map(|b| b.label)
    }

    /// The icon button at `p`, whose tooltip shows after the hover time; `None` elsewhere.
    pub fn tip_at(&self, p: Point) -> Option<&PreviewButton> {
        self.buttons
            .iter()
            .find(|b| b.icon_only && b.rect.contains(p))
    }
}

/// Lays out the card `card` (from [`preview_rect`], or moved) for `note`.
pub fn preview_layout(card: Rect, scale_percent: u32, note: &PreviewNote) -> PreviewLayout {
    // Each edge is rounded from its distance to the card's corner, so nothing drifts.
    let x = |dip: f32| card.left + dip_to_px(dip, scale_percent);
    let y = |dip: f32| card.top + dip_to_px(dip, scale_percent);
    let at = |left: f32, top: f32, right: f32, bottom: f32| Rect {
        left: x(left),
        top: y(top),
        right: x(right),
        bottom: y(bottom),
    };
    let width = CARD_WIDTH_DIP;
    let text_top = text_top_dip(has_media(note));
    let close_left = width - ROW_RIGHT_DIP - CLOSE_DIP;
    let text_left = ROW_LEFT_DIP + ICON_DIP + ROW_GAP_DIP;
    let text_right = close_left - ROW_GAP_DIP;
    let lines = f32::from(content(note, true).message_lines);
    let message_bottom = text_top + LINE_DIP * (1.0 + lines);
    let actions_top = message_bottom + ACTIONS_PAD_DIP;
    let (left, right) = (ACTIONS_PAD_DIP, width - ACTIONS_PAD_DIP);
    let middle = (left + right) / 2.0;
    let row_top = |row: f32| actions_top + (BUTTON_HEIGHT_DIP + BUTTON_GAP_DIP) * row;
    let button = |action, left, right, accent, label, glyph| PreviewButton {
        action,
        rect: at(left, row_top(0.0), right, row_top(0.0) + BUTTON_HEIGHT_DIP),
        accent,
        label,
        glyph,
        icon_only: false,
    };
    let buttons = if matches!(note, PreviewNote::ClipMessage { .. }) {
        Vec::new()
    } else if let PreviewNote::ClipSaved { temporary, .. } = note {
        // Open and Copy divide the space before the square icon buttons.
        let slot = BUTTON_HEIGHT_DIP + BUTTON_GAP_DIP;
        let share_right = if *temporary { right } else { right - slot };
        let end = share_right - slot;
        let middle = (left + end) / 2.0;
        let mut buttons = Vec::with_capacity(3 + usize::from(!temporary));
        buttons.extend([
            button(
                PreviewAction::Open,
                left,
                middle - BUTTON_GAP_DIP / 2.0,
                false,
                CLIP_OPEN,
                None,
            ),
            button(
                PreviewAction::Copy,
                middle + BUTTON_GAP_DIP / 2.0,
                end,
                false,
                CLIP_COPY,
                None,
            ),
            PreviewButton {
                icon_only: true,
                ..button(
                    PreviewAction::Share,
                    share_right - BUTTON_HEIGHT_DIP,
                    share_right,
                    false,
                    snip_win::share::LABEL,
                    Some(snip_win::share::GLYPH),
                )
            },
        ]);
        if !temporary {
            buttons.push(PreviewButton {
                icon_only: true,
                ..button(
                    PreviewAction::Folder,
                    right - BUTTON_HEIGHT_DIP,
                    right,
                    false,
                    CLIP_FOLDER,
                    Some(FOLDER_GLYPH),
                )
            });
        }
        buttons
    } else if matches!(note, PreviewNote::SaveFailed { .. }) {
        vec![
            button(
                PreviewAction::SaveElsewhere,
                left,
                middle - BUTTON_GAP_DIP / 2.0,
                true,
                SAVE_ELSEWHERE,
                None,
            ),
            button(
                PreviewAction::Open,
                middle + BUTTON_GAP_DIP / 2.0,
                right,
                false,
                MARKUP_AND_SHARE,
                None,
            ),
        ]
    } else {
        vec![
            button(
                PreviewAction::Open,
                left,
                middle - BUTTON_GAP_DIP / 2.0,
                false,
                MARKUP_AND_SHARE,
                Some(PEN_GLYPH),
            ),
            button(
                PreviewAction::Share,
                middle + BUTTON_GAP_DIP / 2.0,
                right,
                false,
                snip_win::share::LABEL,
                Some(snip_win::share::GLYPH),
            ),
        ]
    };
    let media = if has_media(note) {
        at(
            MEDIA_INSET_DIP,
            MEDIA_INSET_DIP,
            width - MEDIA_INSET_DIP,
            MEDIA_INSET_DIP + MEDIA_HEIGHT_DIP,
        )
    } else {
        at(0.0, 0.0, 0.0, 0.0)
    };
    let body = if matches!(note, PreviewNote::ClipMessage { .. }) {
        PreviewAction::Dismissed
    } else {
        PreviewAction::Open
    };
    PreviewLayout {
        card,
        media,
        icon: at(
            ROW_LEFT_DIP,
            text_top + ICON_DROP_DIP,
            ROW_LEFT_DIP + ICON_DIP,
            text_top + ICON_DROP_DIP + ICON_DIP,
        ),
        title: at(text_left, text_top, text_right, text_top + LINE_DIP),
        message: at(text_left, text_top + LINE_DIP, text_right, message_bottom),
        close: at(
            close_left,
            text_top - CLOSE_RISE_DIP,
            close_left + CLOSE_DIP,
            text_top - CLOSE_RISE_DIP + CLOSE_DIP,
        ),
        buttons,
        body,
        scale_percent,
    }
}

/// What [`paint_preview`] paints.
pub struct PreviewView<'a> {
    /// Where things are.
    pub layout: &'a PreviewLayout,
    /// What the card says.
    pub note: &'a PreviewNote,
    /// Auto-save was on for this capture: it decides the second line of a good capture.
    pub auto_save: bool,
    /// The picture, from [`cover`]. `None` leaves its room empty.
    pub thumb: Option<&'a Image>,
    /// Windows' dark mode.
    pub dark: bool,
    /// AccentFillColorDefault for the theme, `[b, g, r, a]`
    /// ([`snip_win::accent_color_for_theme`]).
    pub accent: [u8; 4],
    /// What is under the content.
    pub surface: Surface,
    /// What the pointer is over, as the action a click there would give.
    pub hover: Option<PreviewAction>,
    /// What the left button went down on and is still held over.
    pub pressed: Option<PreviewAction>,
    /// The controls still blending into their current look ([`PreviewLooks::blends_at`]);
    /// empty: each shows its current look.
    pub blends: &'a [PreviewBlend],
}

/// How long the card's buttons take to blend into hover and back, and a newer
/// card's content to cross-fade over the old one's: the table's 83 ms, on decelerate.
pub const PREVIEW_BLEND: Duration = Duration::from_millis(snip_geometry::design::motion::FASTER_MS);

/// One of the card's controls blending from an old look into its current one.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PreviewBlend {
    /// The control, by the action a click on it gives.
    pub action: PreviewAction,
    /// The look it blends from.
    pub from: ControlState,
    /// How far the blend is, 0.0 to 1.0 (eased).
    pub t: f32,
}

/// One control's look and the blend into it.
#[derive(Debug, Clone, Copy)]
struct Track {
    action: PreviewAction,
    from: ControlState,
    to: ControlState,
    since: Instant,
}

/// The looks of the card's controls over time: presses show at once, hover blends
/// over [`PREVIEW_BLEND`] on decelerate; one turned back halfway goes back from where it
/// got to.
#[derive(Debug, Clone, Default)]
pub struct PreviewLooks {
    tracks: Vec<Track>,
}

impl PreviewLooks {
    /// Sets each control of `layout` to its look for `hover` and `pressed` at `now`; a
    /// change starts a blend (none with `animate` false). True if any look changed.
    pub fn set(
        &mut self,
        layout: &PreviewLayout,
        hover: Option<PreviewAction>,
        pressed: Option<PreviewAction>,
        now: Instant,
        animate: bool,
    ) -> bool {
        let actions = std::iter::once(PreviewAction::Dismissed)
            .chain(layout.buttons.iter().map(|b| b.action))
            .collect::<Vec<_>>();
        // Controls that are no longer on the card.
        self.tracks.retain(|t| actions.contains(&t.action));
        let mut changed = false;
        for action in actions {
            let to = state_of(look_of(hover, pressed, action));
            let i = match self.tracks.iter().position(|t| t.action == action) {
                Some(i) => i,
                None if to == ControlState::Normal => continue,
                None => {
                    self.tracks.push(Track {
                        action,
                        from: ControlState::Normal,
                        to: ControlState::Normal,
                        since: now,
                    });
                    self.tracks.len() - 1
                }
            };
            let t = &mut self.tracks[i];
            if t.to == to {
                continue;
            }
            changed = true;
            if !animate || super::button_pace(t.to, to).is_zero() {
                t.from = to;
                t.to = to;
                t.since = now;
                continue;
            }
            // Turned back before the blend ended: from where it got to.
            let elapsed = now.saturating_duration_since(t.since);
            let since = if to == t.from && t.from != t.to && elapsed < PREVIEW_BLEND {
                let reached = decelerate(elapsed.as_secs_f32() / PREVIEW_BLEND.as_secs_f32());
                let back = PREVIEW_BLEND.mul_f32(decelerate_inverse(1.0 - reached));
                now.checked_sub(back).unwrap_or(now)
            } else {
                now
            };
            t.from = t.to;
            t.to = to;
            t.since = since;
        }
        changed
    }

    /// The blends still running at `now`; none with `animate` false.
    pub fn blends_at(&self, now: Instant, animate: bool) -> Vec<PreviewBlend> {
        if !animate {
            return Vec::new();
        }
        self.tracks
            .iter()
            .filter(|t| t.from != t.to)
            .filter_map(|t| {
                let elapsed = now.saturating_duration_since(t.since);
                (elapsed < PREVIEW_BLEND).then(|| PreviewBlend {
                    action: t.action,
                    from: t.from,
                    t: decelerate(elapsed.as_secs_f32() / PREVIEW_BLEND.as_secs_f32()),
                })
            })
            .collect()
    }

    /// Whether a blend still runs at `now`.
    pub fn running(&self, now: Instant, animate: bool) -> bool {
        !self.blends_at(now, animate).is_empty()
    }
}

/// How far a newer card's content has cross-faded over the old one's, `since` it began,
/// at `now`: 0.0 to 1.0, on decelerate over [`PREVIEW_BLEND`].
pub fn replace_progress(since: Instant, now: Instant) -> f32 {
    let elapsed = now.saturating_duration_since(since);
    decelerate(elapsed.as_secs_f32() / PREVIEW_BLEND.as_secs_f32())
}

/// The colours of one theme.
struct Theme {
    /// AcrylicBackgroundFillColorDefault's tint, as the opaque fallback.
    solid: [u8; 4],
    /// SurfaceStrokeColorFlyout.
    surface_stroke: [u8; 4],
    /// TextFillColorPrimary.
    text: [u8; 4],
    /// TextFillColorSecondary.
    text_secondary: [u8; 4],
    /// SystemFillColorSuccess.
    success: [u8; 4],
    /// SystemFillColorCaution.
    caution: [u8; 4],
    /// The mark on a status circle (TextFillColorInverse).
    on_status: [u8; 4],
    /// TextOnAccentFillColorPrimary.
    on_accent: [u8; 4],
    /// SubtleFillColorSecondary and SubtleFillColorTertiary: the close button hovered and
    /// pressed.
    subtle_hover: [u8; 4],
    subtle_pressed: [u8; 4],
    /// ControlFillColorDefault, Secondary and Tertiary: a standard button at rest,
    /// hovered and pressed.
    control: [u8; 4],
    control_hover: [u8; 4],
    control_pressed: [u8; 4],
    /// ControlElevationBorder: the ring and the stronger bottom edge of a standard button.
    control_stroke: [u8; 4],
    control_stroke_bottom: [u8; 4],
    /// AccentControlElevationBorder: the same for an accent button.
    accent_stroke: [u8; 4],
    accent_stroke_bottom: [u8; 4],
    /// The hairline around the picture.
    media_stroke: [u8; 4],
    /// ControlFillColorDisabled, AccentFillColorDisabled, TextFillColorDisabled and
    /// TextOnAccentFillColorDisabled: a disabled standard or accent button.
    control_disabled: [u8; 4],
    accent_disabled: [u8; 4],
    text_disabled: [u8; 4],
    on_accent_disabled: [u8; 4],
}

/// The colours of theme `dark`, or of the contrast theme while one is on: Window with a
/// WindowText edge and text, standard buttons in ButtonFace with a ButtonText edge, hover
/// and press in Highlight, disabled in GrayText.
fn card_theme(dark: bool) -> Theme {
    let Some(c) = crate::contrast::current() else {
        return if dark { DARK } else { LIGHT };
    };
    Theme {
        solid: c.window,
        surface_stroke: c.text,
        text: c.text,
        text_secondary: c.text,
        success: c.text,
        caution: c.text,
        on_status: c.window,
        on_accent: c.highlight_text,
        subtle_hover: c.highlight,
        subtle_pressed: c.highlight,
        control: c.button,
        control_hover: c.highlight,
        control_pressed: c.highlight,
        control_stroke: c.button_text,
        control_stroke_bottom: c.button_text,
        accent_stroke: c.highlight,
        accent_stroke_bottom: c.highlight,
        media_stroke: c.text,
        control_disabled: c.button,
        accent_disabled: c.button,
        text_disabled: c.gray,
        on_accent_disabled: c.gray,
    }
}

const DARK: Theme = Theme {
    solid: [0x2c, 0x2c, 0x2c, 0xff],
    surface_stroke: [0x75, 0x75, 0x75, 0x66],
    text: [0xff, 0xff, 0xff, 0xff],
    text_secondary: [0xff, 0xff, 0xff, 0xc8],
    success: [0x5f, 0xcb, 0x6c, 0xff],
    caution: [0x00, 0xe1, 0xfc, 0xff],
    on_status: [0x00, 0x00, 0x00, 0xff],
    on_accent: [0x00, 0x00, 0x00, 0xff],
    subtle_hover: [0xff, 0xff, 0xff, 0x0f],
    subtle_pressed: [0xff, 0xff, 0xff, 0x0b],
    control: [0xff, 0xff, 0xff, 0x0f],
    control_hover: [0xff, 0xff, 0xff, 0x15],
    control_pressed: [0xff, 0xff, 0xff, 0x08],
    control_stroke: [0xff, 0xff, 0xff, 0x18],
    control_stroke_bottom: [0xff, 0xff, 0xff, 0x18],
    accent_stroke: [0xff, 0xff, 0xff, 0x14],
    accent_stroke_bottom: [0x00, 0x00, 0x00, 0x24],
    media_stroke: [0xff, 0xff, 0xff, 0x1a],
    control_disabled: [0xff, 0xff, 0xff, 0x0b],
    accent_disabled: [0xff, 0xff, 0xff, 0x28],
    text_disabled: [0xff, 0xff, 0xff, 0x5d],
    on_accent_disabled: [0xff, 0xff, 0xff, 0x87],
};

const LIGHT: Theme = Theme {
    solid: [0xfc, 0xfc, 0xfc, 0xff],
    surface_stroke: [0x00, 0x00, 0x00, 0x1a],
    text: [0x00, 0x00, 0x00, 0xe4],
    text_secondary: [0x00, 0x00, 0x00, 0x9b],
    success: [0x0f, 0x7b, 0x0f, 0xff],
    caution: [0x00, 0x5d, 0x9d, 0xff],
    on_status: [0xff, 0xff, 0xff, 0xff],
    on_accent: [0xff, 0xff, 0xff, 0xff],
    subtle_hover: [0x00, 0x00, 0x00, 0x0a],
    subtle_pressed: [0x00, 0x00, 0x00, 0x06],
    control: [0xff, 0xff, 0xff, 0xb3],
    control_hover: [0xf9, 0xf9, 0xf9, 0x80],
    control_pressed: [0xf9, 0xf9, 0xf9, 0x4d],
    control_stroke: [0x00, 0x00, 0x00, 0x0f],
    control_stroke_bottom: [0x00, 0x00, 0x00, 0x29],
    accent_stroke: [0xff, 0xff, 0xff, 0x14],
    accent_stroke_bottom: [0x00, 0x00, 0x00, 0x66],
    media_stroke: [0x00, 0x00, 0x00, 0x1a],
    control_disabled: [0xf9, 0xf9, 0xf9, 0x4d],
    accent_disabled: [0x00, 0x00, 0x00, 0x37],
    text_disabled: [0x00, 0x00, 0x00, 0x5c],
    on_accent_disabled: [0xff, 0xff, 0xff, 0xff],
};

/// `bgra` with its alpha scaled by `factor` (0 to 255).
fn fade(bgra: [u8; 4], factor: u8) -> [u8; 4] {
    let [b, g, r, a] = bgra;
    let a = (u16::from(a) * u16::from(factor) + 127) / 255;
    [b, g, r, u8::try_from(a).unwrap_or(u8::MAX)]
}

/// A control's look: at rest, under the pointer, or held down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Look {
    Rest,
    Hover,
    Pressed,
}

fn look(view: &PreviewView<'_>, action: PreviewAction) -> Look {
    look_of(view.hover, view.pressed, action)
}

fn look_of(
    hover: Option<PreviewAction>,
    pressed: Option<PreviewAction>,
    action: PreviewAction,
) -> Look {
    match (hover == Some(action), pressed == Some(action)) {
        (true, true) => Look::Pressed,
        (true, false) => Look::Hover,
        _ => Look::Rest,
    }
}

fn state_of(look: Look) -> ControlState {
    match look {
        Look::Rest => ControlState::Normal,
        Look::Hover => ControlState::Hovered,
        Look::Pressed => ControlState::Pressed,
    }
}

/// The blend of `action`'s control in `view`, if one runs: the look it comes from and how
/// far it is.
fn blend_of(view: &PreviewView<'_>, action: PreviewAction) -> Option<(ControlState, f32)> {
    view.blends
        .iter()
        .find(|b| b.action == action)
        .map(|b| (b.from, b.t))
}

/// The close button's fill and glyph colour in `state` (a subtle button).
fn close_colors(t: &Theme, state: ControlState) -> ([u8; 4], [u8; 4]) {
    // On a contrast theme's Highlight fill, its HighlightText.
    let on_fill = |ink| crate::contrast::current().map_or(ink, |c| c.highlight_text);
    match state {
        ControlState::Hovered => (t.subtle_hover, on_fill(t.text)),
        ControlState::Pressed => (t.subtle_pressed, on_fill(t.text_secondary)),
        _ => ([0, 0, 0, 0], t.text_secondary),
    }
}

/// A Fluent control's elevation border: a 1-pixel ring, over a 1-pixel bottom edge.
fn elevation_border(p: &mut Painter<'_>, r: RectF, radius: f32, ring: [u8; 4], bottom: [u8; 4]) {
    p.clip_button(r, radius, |p| {
        p.fill_rect(
            RectF {
                top: r.bottom - 1.0,
                ..r
            },
            bottom,
        );
    });
    p.stroke_round_rect(r.grow(-0.5), radius - 0.5, 1.0, ring);
}

/// Paints the card of `view`: surface (acrylic layers for [`Surface::System`], all of it
/// for [`Surface::Solid`]), picture, status, texts, close button and buttons. The window
/// fades it as a whole.
pub fn paint_preview(p: &mut Painter<'_>, view: &PreviewView<'_>) {
    paint_surface(p, view);
    paint_content(p, view);
}

/// Paints the card of `to` taking the place of the card of `from` in the same window, `t`
/// of the way (0.0 to 1.0, from [`replace_progress`]): `to`'s surface once, `from`'s
/// content fading out, moved down by `from_dy` pixels (where it was before the window took
/// `to`'s height), and `to`'s fading in.
pub fn paint_preview_replacing(
    p: &mut Painter<'_>,
    from: &PreviewView<'_>,
    from_dy: f32,
    to: &PreviewView<'_>,
    t: f32,
) {
    paint_surface(p, to);
    if t < 1.0 {
        p.opacity(1.0 - t, |p| {
            p.translate(0.0, from_dy, |p| paint_content(p, from));
        });
    }
    if t > 0.0 {
        p.opacity(t, |p| paint_content(p, to));
    }
}

/// Paints the card of `view` as [`paint_preview`] does, its picture `t` of the way in (0.0
/// to 1.0, from [`replace_progress`]): a picture that arrives once the card shows fades in
/// as a newer card's content does, rather than appearing in one frame.
pub fn paint_preview_picture_in(p: &mut Painter<'_>, view: &PreviewView<'_>, t: f32) {
    paint_surface(p, view);
    if let Some(image) = view.thumb {
        p.opacity(t, |p| paint_thumb(p, view.layout, image));
    }
    paint_content(
        p,
        &PreviewView {
            thumb: None,
            ..*view
        },
    );
}

/// The card's picture filling its room, with rounded corners.
fn paint_thumb(p: &mut Painter<'_>, l: &PreviewLayout, image: &Image) {
    let control_radius = dip_to_px(CONTROL_RADIUS_DIP, l.scale_percent) as f32;
    let media = RectF::from(l.media);
    let size = image.size();
    let src = Rect {
        left: 0,
        top: 0,
        right: i32::try_from(size.w).unwrap_or(0),
        bottom: i32::try_from(size.h).unwrap_or(0),
    };
    p.clip_round_rect(media, control_radius, |p| p.bitmap(image, src, media));
}

/// The card's surface under its content.
fn paint_surface(p: &mut Painter<'_>, view: &PreviewView<'_>) {
    let t = &card_theme(view.dark);
    let l = view.layout;
    let card = RectF::from(l.card);
    let radius = dip_to_px(CARD_RADIUS_DIP, l.scale_percent) as f32;
    if super::paint::contrast_surface(p, card, radius, l.scale_percent) {
        return;
    }
    match view.surface {
        Surface::System => acrylic_layers(p, card, radius, view.dark),
        Surface::SystemFlat => {}
        Surface::Solid => {
            p.fill_round_rect(card, radius, t.solid);
            p.stroke_round_rect(card.grow(-0.5), radius - 0.5, 1.0, t.surface_stroke);
        }
    }
}

/// The card's content: picture, status, texts, close button and buttons.
fn paint_content(p: &mut Painter<'_>, view: &PreviewView<'_>) {
    let t = &card_theme(view.dark);
    let l = view.layout;
    let px = |dip: f32| dip_to_px(dip, l.scale_percent) as f32;
    let control_radius = px(CONTROL_RADIUS_DIP);

    // The picture fills its room, with rounded corners and a hairline over its edge.
    let media = RectF::from(l.media);
    if let Some(image) = view.thumb {
        paint_thumb(p, l, image);
    }
    if l.media.width() > 0 {
        p.stroke_round_rect(media.grow(-0.5), control_radius - 0.5, 1.0, t.media_stroke);
    }

    let c = content(view.note, view.auto_save);
    let glyph = |size: f32| TextStyle {
        family: ICON_FONT,
        size: px(size),
        weight: 400,
        align: TextAlign::Center,
    };
    let text = |weight: u16| TextStyle {
        family: UI_FONT,
        size: px(TEXT_SIZE_DIP),
        weight,
        align: TextAlign::Start,
    };

    // The status icon: a coloured circle with a mark on it.
    let icon = RectF::from(l.icon);
    let (circle, mark) = match c.status {
        Status::Success => (t.success, STATUS_CHECK),
        Status::Caution => (t.caution, STATUS_EXCLAMATION),
    };
    p.text(STATUS_CIRCLE, icon, &glyph(GLYPH_DIP), circle);
    p.text(mark, icon, &glyph(GLYPH_DIP), t.on_status);

    // Text that does not fit ends with "…".
    p.text_lines(c.title, RectF::from(l.title), &text(600), t.text, 1);
    p.text_lines(
        c.message,
        RectF::from(l.message),
        &text(400),
        t.text_secondary,
        c.message_lines,
    );

    // The close button (a subtle button).
    let close = RectF::from(l.close);
    let (mut fill, mut close_color) =
        close_colors(t, state_of(look(view, PreviewAction::Dismissed)));
    if let Some((from, k)) = blend_of(view, PreviewAction::Dismissed) {
        let (from_fill, from_color) = close_colors(t, from);
        fill = mix(from_fill, fill, k);
        close_color = mix(from_color, close_color, k);
    }
    if fill[3] > 0 {
        p.fill_round_rect(close, control_radius, fill);
    }
    p.text(CLOSE_GLYPH, close, &glyph(CLOSE_GLYPH_DIP), close_color);

    for b in &l.buttons {
        let state = state_of(look(view, b.action));
        let accent = b.accent.then_some(view.accent);
        paint_push_button_mixed(
            p,
            RectF::from(b.rect),
            if b.icon_only { "" } else { b.label },
            b.glyph,
            accent,
            state,
            blend_of(view, b.action),
            view.dark,
            l.scale_percent,
        );
    }
}

/// AccentFillColorDisabled and TextOnAccentFillColorDisabled in theme `dark`: a
/// disabled accent control and what is on it.
pub(crate) fn accent_disabled(dark: bool) -> ([u8; 4], [u8; 4]) {
    let t = &card_theme(dark);
    (t.accent_disabled, t.on_accent_disabled)
}

/// The colours of a WinUI push button in one state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PushButtonColors {
    fill: [u8; 4],
    ring: [u8; 4],
    bottom: [u8; 4],
    fg: [u8; 4],
}

impl PushButtonColors {
    fn mix(self, to: PushButtonColors, t: f32) -> PushButtonColors {
        PushButtonColors {
            fill: mix(self.fill, to.fill, t),
            ring: mix(self.ring, to.ring, t),
            bottom: mix(self.bottom, to.bottom, t),
            fg: mix(self.fg, to.fg, t),
        }
    }
}

fn push_button_colors(
    state: ControlState,
    accent: Option<[u8; 4]>,
    dark: bool,
) -> PushButtonColors {
    let t = &card_theme(dark);
    if let Some(c) = crate::contrast::current() {
        return contrast_push_button(&c, state, accent.is_some());
    }
    if let Some(accent) = accent {
        // AccentFillColorDefault, Secondary (90 %) and Tertiary (80 %).
        let fill = match state {
            ControlState::Hovered => fade(accent, 0xe6),
            ControlState::Pressed => fade(accent, 0xcc),
            ControlState::Disabled => t.accent_disabled,
            ControlState::Normal | ControlState::Checked => accent,
        };
        if state == ControlState::Disabled {
            PushButtonColors {
                fill,
                ring: [0, 0, 0, 0],
                bottom: [0, 0, 0, 0],
                fg: t.on_accent_disabled,
            }
        } else {
            PushButtonColors {
                fill,
                ring: t.accent_stroke,
                bottom: t.accent_stroke_bottom,
                fg: t.on_accent,
            }
        }
    } else {
        let fill = match state {
            ControlState::Hovered => t.control_hover,
            ControlState::Pressed => t.control_pressed,
            ControlState::Disabled => t.control_disabled,
            ControlState::Normal | ControlState::Checked => t.control,
        };
        let fg = match state {
            ControlState::Pressed => t.text_secondary,
            ControlState::Disabled => t.text_disabled,
            _ => t.text,
        };
        PushButtonColors {
            fill,
            ring: t.control_stroke,
            bottom: t.control_stroke_bottom,
            fg,
        }
    }
}

/// A push button in contrast theme `c`: a standard one in ButtonFace with ButtonText and a
/// ButtonText edge, an accent one in Highlight with HighlightText; under the pointer or
/// pressed, Highlight with HighlightText (the accent one swapped, as WinUI's); disabled,
/// GrayText on ButtonFace with a GrayText edge.
fn contrast_push_button(
    c: &crate::contrast::Contrast,
    state: ControlState,
    accent: bool,
) -> PushButtonColors {
    let both = |fill, edge, fg| PushButtonColors {
        fill,
        ring: edge,
        bottom: edge,
        fg,
    };
    match (state, accent) {
        (ControlState::Disabled, _) => both(c.button, c.gray, c.gray),
        (ControlState::Hovered | ControlState::Pressed, true) => {
            both(c.highlight_text, c.highlight, c.highlight)
        }
        (ControlState::Hovered | ControlState::Pressed, false) => {
            both(c.highlight, c.highlight, c.highlight_text)
        }
        (_, true) => both(c.highlight, c.highlight, c.highlight_text),
        (_, false) => both(c.button, c.button_text, c.button_text),
    }
}

/// A WinUI button (standard, or accent with `accent`'s colour) in `r` in `state`: its fill
/// and elevation border, and `glyph` (if any) and `label` centred together; the corner
/// card's buttons, and the clip window's text buttons.
/// Fill, border and label blend from `blend` into `state`.
#[allow(clippy::too_many_arguments, reason = "one button's full description")]
pub(crate) fn paint_push_button_blended(
    p: &mut Painter<'_>,
    r: RectF,
    label: &str,
    glyph: Option<&str>,
    accent: Option<[u8; 4]>,
    state: ControlState,
    blend: Option<&Blend>,
    dark: bool,
    scale: u32,
) {
    let blend = blend.map(|b| (b.from, b.t));
    paint_push_button_mixed(p, r, label, glyph, accent, state, blend, dark, scale);
}

/// [`paint_push_button_blended`], blending fill, border and label from the look `blend` gives
/// into `state`, `blend`'s share of the way.
#[allow(clippy::too_many_arguments, reason = "one button's full description")]
fn paint_push_button_mixed(
    p: &mut Painter<'_>,
    r: RectF,
    label: &str,
    glyph: Option<&str>,
    accent: Option<[u8; 4]>,
    state: ControlState,
    blend: Option<(ControlState, f32)>,
    dark: bool,
    scale: u32,
) {
    let px = |dip: f32| dip_to_px(dip, scale) as f32;
    let control_radius = px(CONTROL_RADIUS_DIP);
    let mut colors = push_button_colors(state, accent, dark);
    if let Some((from, k)) = blend {
        colors = push_button_colors(from, accent, dark).mix(colors, k);
    }
    p.fill_round_rect(r, control_radius, colors.fill);
    if colors.ring[3] > 0 || colors.bottom[3] > 0 {
        elevation_border(p, r, control_radius, colors.ring, colors.bottom);
    }
    let fg = colors.fg;
    let glyph_style = TextStyle {
        family: ICON_FONT,
        size: px(GLYPH_DIP),
        weight: 400,
        align: TextAlign::Center,
    };
    let label_style = TextStyle {
        family: UI_FONT,
        size: px(TEXT_SIZE_DIP),
        weight: 400,
        align: TextAlign::Start,
    };
    // The glyph and label, centred together.
    let label_width = p.text_width(label, &label_style);
    let glyph_width = match glyph {
        Some(_) if label.is_empty() => px(GLYPH_DIP),
        Some(_) => px(GLYPH_DIP) + px(GLYPH_GAP_DIP),
        None => 0.0,
    };
    let left = (r.left + (r.right - r.left - glyph_width - label_width) / 2.0).round();
    if let Some(g) = glyph {
        let at = RectF {
            left,
            right: left + px(GLYPH_DIP),
            ..r
        };
        p.text(g, at, &glyph_style, fg);
    }
    let at = RectF {
        left: left + glyph_width,
        ..r
    };
    p.text(label, at, &label_style, fg);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_save_says_why_in_the_sheets_words() {
        let note = |kind| PreviewNote::SaveFailed {
            reason: String::new(),
            kind,
        };
        assert_eq!(
            preview_lines(&note(SaveFailure::FolderMissing), true),
            (
                "Can\u{2019}t find your screenshots folder",
                "Your screenshot wasn\u{2019}t saved, check your automatic save folder preferences \
                 in app settings."
            )
        );
        assert_eq!(
            preview_lines(&note(SaveFailure::NoPermission), true),
            (
                "Can\u{2019}t save to screenshots folder",
                "You don\u{2019}t have permission to save to this folder. For help, contact \
                 your admin or support person."
            )
        );
        assert_eq!(
            preview_lines(&note(SaveFailure::DiskFull), true),
            (
                "Couldn\u{2019}t automatically save screenshot",
                "Free up some disk space, then try again."
            )
        );
        assert_eq!(
            preview_lines(&note(SaveFailure::AlreadyExists), false),
            (
                "Couldn\u{2019}t save that image",
                "Another file already has that name. Choose another name."
            )
        );
        assert_eq!(
            preview_lines(&note(SaveFailure::Other), true),
            (
                "Couldn\u{2019}t automatically save screenshot",
                "Wait a bit, then try again."
            )
        );
    }

    #[test]
    fn motion_pass_card_press_interrupts_hover_at_once() {
        let layout = preview_layout(rect(0, 0, 360, 316), 100, &PreviewNote::None);
        let mut looks = PreviewLooks::default();
        let start = Instant::now();
        let open = Some(PreviewAction::Open);
        looks.set(&layout, open, None, start, true);
        let down = start + PREVIEW_BLEND / 4;
        assert!(looks.set(&layout, open, open, down, true));
        assert!(!looks.running(down, true));
        looks.set(&layout, open, None, down, true);
        assert_eq!(looks.blends_at(down, true)[0].from, ControlState::Pressed);
        assert!(!looks.running(down + PREVIEW_BLEND, true));
    }

    /// The card's buttons blend into hover and back over 83 ms on decelerate: halfway is neither
    /// look, a turn back goes on from where it got to, and with "Animation effects" off nothing
    /// blends.
    #[test]
    fn the_card_s_buttons_blend_both_ways_without_a_jump() {
        let l = preview_layout(rect(0, 0, 360, 316), 100, &PreviewNote::None);
        let open = PreviewAction::Open;
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let mut looks = PreviewLooks::default();
        assert!(looks.set(&l, Some(open), None, t0, true));
        let at = |looks: &PreviewLooks, now| {
            looks
                .blends_at(now, true)
                .into_iter()
                .find(|b| b.action == open)
        };
        let half = at(&looks, ms(20)).unwrap();
        assert_eq!(half.from, ControlState::Normal);
        assert!(half.t > 0.3 && half.t < 0.9, "{}", half.t);
        // The pointer leaves at 20 ms: back from the same mix, not from the hover look.
        assert!(looks.set(&l, None, None, ms(20), true));
        let back = at(&looks, ms(20)).unwrap();
        assert_eq!(back.from, ControlState::Hovered);
        assert!(
            (back.t - (1.0 - half.t)).abs() < 0.02,
            "{} {}",
            back.t,
            half.t
        );
        assert!(at(&looks, ms(20) + PREVIEW_BLEND).is_none());
        // Off: the look changes at once.
        let mut off = PreviewLooks::default();
        assert!(off.set(&l, Some(open), None, t0, false));
        assert!(off.blends_at(t0, false).is_empty());
    }

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    fn failed_save() -> PreviewNote {
        PreviewNote::SaveFailed {
            reason: String::new(),
            kind: SaveFailure::Other,
        }
    }

    #[test]
    fn layout_at_100_percent_matches_the_mockup() {
        assert_eq!(card_height_dip(&PreviewNote::None), 316.0);
        let card = rect(0, 0, 360, 316);
        let l = preview_layout(card, 100, &PreviewNote::None);
        assert_eq!(l.media, rect(8, 8, 352, 200));
        assert_eq!(l.icon, rect(16, 214, 32, 230));
        assert_eq!(l.title, rect(44, 212, 308, 232));
        assert_eq!(l.message, rect(44, 232, 308, 252));
        assert_eq!(l.close, rect(320, 206, 352, 238));
        assert_eq!(l.buttons.len(), 2);
        assert_eq!(l.buttons[0].rect, rect(16, 268, 176, 300));
        assert_eq!(l.buttons[1].rect, rect(184, 268, 344, 300));
        assert_eq!(l.buttons[1].action, PreviewAction::Share);
        assert!(!l.buttons[1].accent);
        assert_eq!(l.buttons[0].action, PreviewAction::Open);
        // A standard button: accent is kept for a failed save's "Save elsewhere".
        assert!(!l.buttons[0].accent);
    }

    #[test]
    fn save_failed_has_two_buttons_side_by_side() {
        let note = failed_save();
        assert_eq!(card_height_dip(&note), 336.0);
        let l = preview_layout(rect(0, 0, 360, 336), 100, &note);
        let got: Vec<_> = l
            .buttons
            .iter()
            .map(|b| (b.action, b.rect, b.accent))
            .collect();
        assert_eq!(
            got,
            vec![
                (PreviewAction::SaveElsewhere, rect(16, 288, 176, 320), true),
                (PreviewAction::Open, rect(184, 288, 344, 320), false),
            ]
        );
    }

    /// A saved recording's card has its picture, and Open, Copy, Share and the folder ("Open screen
    /// recordings folder", an icon button) in one row, none of them accent; a click
    /// elsewhere opens the clip.
    #[test]
    fn a_saved_recording_has_four_buttons() {
        let saved = PreviewNote::ClipSaved {
            warning: None,
            temporary: false,
        };
        assert_eq!(card_height_dip(&saved), 336.0);
        let l = preview_layout(rect(0, 0, 360, 336), 100, &saved);
        assert_eq!(l.media, rect(8, 8, 352, 200));
        let got: Vec<_> = l
            .buttons
            .iter()
            .map(|b| (b.action, b.rect, b.accent, b.label))
            .collect();
        assert_eq!(
            got,
            vec![
                (
                    PreviewAction::Open,
                    rect(16, 288, 136, 320),
                    false,
                    CLIP_OPEN
                ),
                (
                    PreviewAction::Copy,
                    rect(144, 288, 264, 320),
                    false,
                    CLIP_COPY
                ),
                (
                    PreviewAction::Share,
                    rect(272, 288, 304, 320),
                    false,
                    snip_win::share::LABEL
                ),
                (
                    PreviewAction::Folder,
                    rect(312, 288, 344, 320),
                    false,
                    CLIP_FOLDER
                ),
            ]
        );
        assert_eq!(l.hit(Point { x: 100, y: 100 }), Some(PreviewAction::Open));
        assert_eq!(l.hit(Point { x: 330, y: 300 }), Some(PreviewAction::Folder));
        // Both icon buttons have names and tips.
        assert_eq!(
            l.tip_at(Point { x: 288, y: 300 }).map(|b| b.label),
            Some("Share")
        );
        assert_eq!(l.name_at(Point { x: 288, y: 300 }), Some("Share"));
        let tipped = l.tip_at(Point { x: 330, y: 300 }).map(|b| b.label);
        assert_eq!(tipped, Some(CLIP_FOLDER));
        assert_eq!(l.name_at(Point { x: 330, y: 300 }), Some(CLIP_FOLDER));
        assert!(l.tip_at(Point { x: 100, y: 300 }).is_none());
        // No card is taller: the window made for it never grows.
        let tallest = tallest_preview_rect(rect(0, 0, 1000, 1000), 100);
        let notes = [
            saved.clone(),
            PreviewNote::ClipSaved {
                warning: Some(ClipWarning::new("", LONG)),
                temporary: false,
            },
            PreviewNote::None,
            PreviewNote::CopyFailed,
            // The longest of the four failed-save texts.
            PreviewNote::SaveFailed {
                reason: String::new(),
                kind: SaveFailure::NoPermission,
            },
            PreviewNote::MaybeProtected,
            PreviewNote::ClipMessage(ClipWarning::new("", LONG)),
        ];
        for n in &notes {
            let r = preview_rect(rect(0, 0, 1000, 1000), 100, n);
            assert!(r.top >= tallest.top, "{n:?}");
        }
    }

    /// A temporary recording's card (auto-save off: copied, never saved) has Open, Copy and Share
    /// side by side as a saved one has, and no "Open screen recordings folder": one row of
    /// buttons, the card as tall.
    #[test]
    fn a_temporary_recording_has_no_folder_button() {
        let copied = PreviewNote::ClipSaved {
            warning: None,
            temporary: true,
        };
        assert_eq!(card_height_dip(&copied), 336.0);
        let l = preview_layout(rect(0, 0, 360, 336), 100, &copied);
        assert_eq!(l.media, rect(8, 8, 352, 200));
        let got: Vec<_> = l.buttons.iter().map(|b| (b.action, b.rect)).collect();
        assert_eq!(
            got,
            [
                (PreviewAction::Open, rect(16, 288, 156, 320)),
                (PreviewAction::Copy, rect(164, 288, 304, 320)),
                (PreviewAction::Share, rect(312, 288, 344, 320)),
            ]
        );
        assert_eq!(l.hit(Point { x: 100, y: 330 }), Some(PreviewAction::Open));
    }

    /// Longer than any card's room.
    const LONG: &str = "word word word word word word word word word word word word word word \
                        word word word word word word word word word word word word word word \
                        word word word word word word word word word word word word word word";

    /// The review of 7a-card: a clip saved after a problem keeps its picture and its four
    /// buttons, and says the problem with the caution mark.
    #[test]
    fn a_saved_recording_with_a_warning_keeps_its_buttons() {
        let note = PreviewNote::ClipSaved {
            warning: Some(ClipWarning::new(
                "Your video was saved without sound",
                "Make sure your audio device is on, isn\u{2019}t being used by another app, and \
                 Facet can use it.",
            )),
            temporary: false,
        };
        // Three lines of warning: 20 DIPs more than the plain card.
        assert_eq!(card_height_dip(&note), 356.0);
        let l = preview_layout(rect(0, 0, 360, 356), 100, &note);
        assert_eq!(l.media, rect(8, 8, 352, 200));
        let actions: Vec<_> = l.buttons.iter().map(|b| b.action).collect();
        assert_eq!(
            actions,
            [
                PreviewAction::Open,
                PreviewAction::Copy,
                PreviewAction::Share,
                PreviewAction::Folder
            ]
        );
        assert_eq!(content(&note, true).status, Status::Caution);
        assert_eq!(
            preview_lines(&note, true),
            (
                "Your video was saved without sound",
                "Make sure your audio device is on, isn\u{2019}t being used by another app, and \
                 Facet can use it."
            )
        );
    }

    /// A recording's message: no picture and no button, its lines wrapped; a click on it
    /// only dismisses.
    #[test]
    fn a_recording_message_has_text_only() {
        let note = PreviewNote::ClipMessage(ClipWarning::new(
            "Recording stopped",
            "A display has been disconnected. Check the connection, then try again.",
        ));
        assert_eq!(message_lines("Free up some disk space, then try again."), 1);
        assert_eq!(card_height_dip(&note), 92.0);
        let l = preview_layout(rect(0, 0, 360, 92), 100, &note);
        assert_eq!(l.media.width(), 0);
        assert!(l.buttons.is_empty());
        assert_eq!(l.title, rect(44, 16, 308, 36));
        assert_eq!(l.message, rect(44, 36, 308, 76));
        assert_eq!(l.close, rect(320, 10, 352, 42));
        assert_eq!(
            l.hit(Point { x: 100, y: 50 }),
            Some(PreviewAction::Dismissed)
        );
        assert_eq!(message_lines(&"word ".repeat(80)), 4);
    }

    /// A window that hides itself from captures is named on a caution card: what was behind
    /// it was captured, or it shows black.
    #[test]
    fn a_window_hiding_from_captures_is_named() {
        let behind = PreviewNote::hides_itself("Battlefield\u{2122} 6", false);
        assert_eq!(content(&behind, true).status, Status::Caution);
        assert_eq!(
            preview_lines(&behind, true),
            (
                "Battlefield\u{2122} 6 hides itself from screenshots",
                "What was behind it was captured instead."
            )
        );
        let black = PreviewNote::hides_itself("Player", true);
        assert_eq!(preview_lines(&black, false).1, "It shows black.");
    }

    /// Narrator: the card's two lines as one text in Snipping Tool's words,
    /// and the buttons by their labels, the close button "Close"; the rest of the card is
    /// the card itself.
    #[test]
    fn narrator_hears_the_cards_lines_and_its_buttons_names() {
        assert_eq!(
            preview_announcement(&PreviewNote::None, false),
            "Screenshot copied to clipboard. Automatic save is turned off."
        );
        assert_eq!(
            preview_announcement(&PreviewNote::CopyFailed, true),
            "Couldn\u{2019}t copy that image. Automatically saved to screenshots folder."
        );
        assert_eq!(
            preview_announcement(
                &PreviewNote::ClipSaved {
                    warning: None,
                    temporary: false
                },
                true
            ),
            "Screen recording saved. Screen recordings are automatically saved to your Screen \
             Recordings folder."
        );
        // Auto-save off: the clip was copied, not saved.
        assert_eq!(
            preview_announcement(
                &PreviewNote::ClipSaved {
                    warning: None,
                    temporary: true
                },
                false
            ),
            "Screen recording copied to clipboard. Automatic save is turned off. This copy is \
             deleted after a day."
        );
        let l = preview_layout(rect(0, 0, 360, 316), 100, &PreviewNote::None);
        let at = |x, y| l.name_at(Point { x, y });
        assert_eq!(at(330, 220), Some("Close"));
        assert_eq!(at(100, 280), Some(MARKUP_AND_SHARE));
        assert_eq!(at(270, 280), Some("Share"));
        assert_eq!(at(100, 100), None);
        let l = preview_layout(rect(0, 0, 360, 336), 100, &failed_save());
        assert_eq!(l.name_at(Point { x: 100, y: 300 }), Some(SAVE_ELSEWHERE));
    }

    /// A click on the card outside its buttons opens the editor, as Snipping Tool's
    /// notification does (with auto-save off there is no file to show), on the picture, the
    /// text and the padding alike, and on the card of a failed save too.
    #[test]
    fn a_click_on_the_card_outside_its_buttons_opens_the_editor() {
        let l = preview_layout(rect(0, 0, 360, 316), 100, &PreviewNote::None);
        for (x, y) in [
            (100, 100),
            (100, 240),
            (4, 4),
            (355, 310),
            (16, 264),
            (100, 280),
        ] {
            assert_eq!(
                l.hit(Point { x, y }),
                Some(PreviewAction::Open),
                "at {x},{y}"
            );
        }
        // The close button dismisses; off the card, nothing.
        assert_eq!(
            l.hit(Point { x: 330, y: 220 }),
            Some(PreviewAction::Dismissed)
        );
        assert_eq!(l.hit(Point { x: 400, y: 100 }), None);
        let l = preview_layout(rect(0, 0, 360, 336), 100, &failed_save());
        let at = |x, y| l.hit(Point { x, y });
        assert_eq!(at(100, 100), Some(PreviewAction::Open));
        assert_eq!(at(100, 300), Some(PreviewAction::SaveElsewhere));
        assert_eq!(at(300, 300), Some(PreviewAction::Open));
        assert_eq!(at(180, 300), Some(PreviewAction::Open));
    }

    #[test]
    fn cover_cuts_the_long_side_and_fills_the_room() {
        let room = Size { w: 344, h: 192 };
        let wide = Bitmap::new(Size { w: 1920, h: 540 });
        assert_eq!(cover(&wide, room).size, room);
        let tall = Bitmap::new(Size { w: 400, h: 1200 });
        assert_eq!(cover(&tall, room).size, room);
        // Smaller than the room: the cut is kept at its own size.
        let small = Bitmap::new(Size { w: 100, h: 100 });
        assert_eq!(cover(&small, room).size, Size { w: 100, h: 56 });
        assert_eq!(cover(&small, Size { w: 0, h: 0 }).size, Size { w: 0, h: 0 });
    }

    /// A bitmap of `size` whose bytes are a fixed pseudo-random sequence.
    fn noise(size: Size) -> Bitmap {
        let mut b = Bitmap::new(size);
        let mut x = 0x2545_f491_u32;
        for v in &mut b.bgra {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            *v = (x >> 24) as u8;
        }
        b
    }

    /// The box filter as it was first written: every output pixel sums its source pixels
    /// directly, from a copy of the part.
    fn reference_thumbnail(src: &Bitmap, part: Rect, max: Size) -> Bitmap {
        let part = src
            .crop(part)
            .unwrap_or_else(|| Bitmap::new(Size { w: 0, h: 0 }));
        let (sw, sh) = (u64::from(part.size.w), u64::from(part.size.h));
        let (mw, mh) = (u64::from(max.w), u64::from(max.h));
        let (dw, dh) = if mw * sh <= mh * sw {
            (mw, (sh * mw + sw / 2) / sw)
        } else {
            ((sw * mh + sh / 2) / sh, mh)
        };
        if dw >= sw && dh >= sh {
            return part;
        }
        let size = Size {
            w: dw.max(1) as u32,
            h: dh.max(1) as u32,
        };
        let mut out = Bitmap::new(size);
        let span = |i: u64, n: u64, len: u64| {
            let a = i * len / n;
            ((a) as usize, (((i + 1) * len / n).max(a + 1)) as usize)
        };
        for y in 0..u64::from(size.h) {
            let (y0, y1) = span(y, u64::from(size.h), sh);
            for x in 0..u64::from(size.w) {
                let (x0, x1) = span(x, u64::from(size.w), sw);
                let mut sum = [0u64; 4];
                for yy in y0..y1 {
                    for xx in x0..x1 {
                        let at = (yy * part.size.w as usize + xx) * 4;
                        for (c, s) in sum.iter_mut().enumerate() {
                            *s += u64::from(part.bgra[at + c]);
                        }
                    }
                }
                let count = ((x1 - x0) * (y1 - y0)) as u64;
                let at = (y as usize * size.w as usize + x as usize) * 4;
                for (c, s) in sum.iter().enumerate() {
                    out.bgra[at + c] = ((s + count / 2) / count) as u8;
                }
            }
        }
        out
    }

    #[test]
    fn pin_uses_the_edited_rows_even_across_a_scale_boundary() {
        let src = noise(Size { w: 109, h: 91 });
        let crop = rect(5, 11, 101, 83);
        let strip = rect(5, 24, 101, 36);
        let mut patch = Bitmap::new(strip.size());
        patch.bgra.as_chunks_mut::<4>().0.fill([0, 0, 0, 255]);
        let mut painted = src.crop(crop).unwrap();
        let offset = (strip.top - crop.top) as usize * crop.width() as usize * 4;
        painted.bgra[offset..offset + patch.bgra.len()].copy_from_slice(&patch.bgra);
        for max in [crop.size(), Size { w: 13, h: 11 }, Size { w: 64, h: 60 }] {
            let actual = thumbnail_with_strip(&src, crop, Some((strip, &patch)), max);
            assert_eq!(actual, thumbnail(&painted, max));
            assert_eq!(
                thumbnail_with_strip(&src, crop, None, max),
                reference_thumbnail(&src, crop, max)
            );
        }
        let fits = |r, b: &Bitmap| thumbnail_with_strip(&src, crop, Some((r, b)), crop.size());
        assert!(fits(strip.translate(1, 0), &patch).bgra.is_empty());
        assert!(fits(strip.translate(0, -14), &patch).bgra.is_empty());
        patch.bgra.pop();
        assert!(fits(strip, &patch).bgra.is_empty());
    }

    #[test]
    fn thumbnail_of_a_part_reads_it_in_place_with_the_same_pixels() {
        let src = noise(Size { w: 517, h: 233 });
        let max = Size { w: 61, h: 40 };
        for part in [
            rect(0, 0, 517, 233),
            rect(37, 11, 400, 230),
            rect(100, 0, 333, 233),
            rect(5, 5, 9, 200),
        ] {
            assert_eq!(
                thumbnail_of(&src, part, max),
                reference_thumbnail(&src, part, max),
                "{part:?}"
            );
        }
        // A part outside the source gives nothing.
        assert_eq!(
            thumbnail_of(&src, rect(500, 0, 600, 10), max).size,
            Size { w: 0, h: 0 }
        );
    }

    #[test]
    fn small_boxes_match_the_reference_across_the_half_size_cutoff() {
        let mut src = noise(Size { w: 47, h: 31 });
        // Cover maximum sums and ties, including the alpha channel.
        src.bgra[..47 * 12 * 4].fill(255);
        src.bgra[47 * 3 * 4..47 * 4 * 4].fill(254);
        for part in [
            rect(1, 1, 45, 29),
            rect(2, 2, 47, 31),
            rect(0, 0, 1, 31),
            rect(0, 12, 47, 13),
        ] {
            for w in 1..=47 {
                for h in [1, 14, 15, 16, 29, 31] {
                    let max = Size { w, h };
                    assert_eq!(
                        thumbnail_of(&src, part, max),
                        reference_thumbnail(&src, part, max),
                        "{part:?} into {max:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn large_near_size_crops_match_the_reference_at_the_right_edge() {
        let mut src = noise(Size { w: 747, h: 721 });
        let part = rect(5, 3, 746, 718);
        // Long runs of ties, alpha included. Keep a sentinel outside the crop.
        src.bgra[747 * 6 * 4..747 * 9 * 4].fill(254);
        src.bgra[747 * 9 * 4..747 * 11 * 4].fill(255);
        for w in 736..=739 {
            let max = Size { w, h: 715 };
            assert_eq!(
                thumbnail_of(&src, part, max),
                reference_thumbnail(&src, part, max),
                "{w}"
            );
        }
    }

    #[test]
    fn thumbnail_recip_and_simd_paths_match_reference_exactly() {
        // Sweep critical rounding boundaries for counts across small, medium and large ranges.
        for count in (1u64..=2048).chain([
            4095,
            4096,
            4097,
            65_535,
            65_536,
            1_000_000,
            MAX_THUMB_RECIP_COUNT,
            MAX_THUMB_RECIP_COUNT + 1,
        ]) {
            let recip = thumb_recip(count);
            let half = count / 2;
            for q in 0u64..=255 {
                let s_max = (255 * count).min(q * count + (count - 1).saturating_sub(half));
                let s_min = (q * count).saturating_sub(half);
                for s in [s_min, s_max, (s_min + s_max) / 2] {
                    if s <= 255 * count {
                        let want = ((s + half) / count) as u8;
                        assert_eq!(
                            thumb_avg_channel(s, count, recip),
                            want,
                            "count={count}, s={s}"
                        );
                    }
                }
            }
        }

        // Exercises >255 rows per output row (u32 accumulation path) and odd widths.
        let tall = noise(Size { w: 37, h: 600 });
        assert_eq!(
            thumbnail(&tall, Size { w: 7, h: 2 }),
            reference_thumbnail(&tall, rect(0, 0, 37, 600), Size { w: 7, h: 2 })
        );

        // Exercises parallel split path (>= THUMB_SPLIT_MIN_PIXELS) with odd source/dest sizes.
        let big = noise(Size { w: 1201, h: 701 });
        assert_eq!(
            thumbnail(&big, Size { w: 364, h: 180 }),
            reference_thumbnail(&big, rect(0, 0, 1201, 701), Size { w: 364, h: 180 })
        );
    }

    #[test]
    fn cover_takes_the_middle() {
        // Left third black, middle white, right third black: the square cut is white.
        let mut b = Bitmap::new(Size { w: 3, h: 1 });
        b.bgra
            .copy_from_slice(&[0, 0, 0, 255, 255, 255, 255, 255, 0, 0, 0, 255]);
        let c = cover(&b, Size { w: 1, h: 1 });
        assert_eq!(c.bgra, vec![255, 255, 255, 255]);
    }

    #[test]
    fn push_button_blends_between_states() {
        let accent = [0xff, 0xc2, 0x4c, 0xff];
        let rest = push_button_colors(ControlState::Normal, Some(accent), true);
        let disabled = push_button_colors(ControlState::Disabled, Some(accent), true);
        assert_eq!(rest.mix(disabled, 0.0), rest);
        assert_eq!(rest.mix(disabled, 1.0), disabled);
        // Halfway into disabled: border fades from opaque-ish to clear without jumping.
        let mid = rest.mix(disabled, 0.5);
        assert!(mid.ring[3] > 0 && mid.ring[3] < rest.ring[3], "{mid:?}");
        assert!(
            mid.bottom[3] > 0 && mid.bottom[3] < rest.bottom[3],
            "{mid:?}"
        );
        // Standard button: hover and press interpolate fill alpha smoothly.
        let std_rest = push_button_colors(ControlState::Normal, None, true);
        let std_hover = push_button_colors(ControlState::Hovered, None, true);
        let std_mid = std_rest.mix(std_hover, 0.5);
        assert!(
            std_mid.fill[3] > std_rest.fill[3] && std_mid.fill[3] < std_hover.fill[3],
            "{std_mid:?}"
        );
    }

    /// A thumbnail so much narrower than its picture that each pixel sums more than 66,051
    /// columns of 255 rows: past what 32 bits hold for a channel of white. Still the mean.
    #[test]
    fn a_thumbnail_of_a_very_wide_picture_does_not_overflow_its_sums() {
        let mut wide = Bitmap::new(Size { w: 66_052, h: 255 });
        wide.bgra.fill(255);
        let t = thumbnail(&wide, Size { w: 1, h: 1 });
        assert_eq!(t.size, Size { w: 1, h: 1 });
        assert_eq!(t.bgra, [255; 4]);
    }
}
