//! "Open a picture" helpers for Home: file-name formatting, error copy, drag classification,
//! and the expanding accent drop frame painted over Home's stage sheet.

use std::path::Path;

use gpui::{Bounds, Hsla, Pixels, Point, SharedString, Window, fill, point, px, size};
use snip_ipc::OpenFailure;

use crate::theme::{Palette, RADIUS_CONTROL};
use crate::widgets::info_bar::Severity;

/// Maximum characters shown for an opened file's name in Home's bars and "Opening …" line.
pub const MAX_FILE_NAME_CHARS: usize = 40;

/// Dash period of the drop frame's marching border: 6 DIP dash, 4 DIP gap.
pub const DROP_DASH_PERIOD: u8 = 10;
const DROP_DASH: f32 = 6.0;
const DROP_STROKE: f32 = 2.0;
const DROP_CORNER_ARM: f32 = 18.0;
const DROP_CORNER_THICK: f32 = 4.0;
const DROP_INSET: f32 = 13.0;

/// Button and menu row label.
pub const OPEN_PICTURE: &str = "Open a picture";
/// Tooltip on the command-bar button.
pub const OPEN_PICTURE_TIP: &str = "Open a picture (Ctrl + O)";
/// Action button on the file-problem InfoBars.
pub const OPEN_ANOTHER: &str = "Open another";
/// Stage headline while dragging a supported picture over Home.
pub const DROP_HEADLINE: &str = "Drop to open it";
/// Stage subtitle while dragging a supported picture over Home.
pub const DROP_LINE: &str = "It opens in the editor. The file itself stays as it is";
/// Stage headline while dragging an unsupported file over Home.
pub const WRONG_DRAG_HEADLINE: &str = "Facet can\u{2019}t open this kind of file";
/// Stage subtitle while dragging an unsupported file over Home.
pub const WRONG_DRAG_LINE: &str = "PNG, JPG, BMP and WebP pictures work";

/// What is currently dragged over Home's window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragKind {
    /// One supported picture file (or multiple files, which drop into the "one at a time" bar).
    Good,
    /// An unsupported extension. Core checks the file itself off the UI thread.
    Wrong,
}

/// What the stage's headline and keys line currently show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StageWords {
    /// Normal resting state: "Capture anything on your screen" and the shortcut keycaps.
    Rest,
    /// A supported file is dragged over Home.
    Drop,
    /// An unsupported file is dragged over Home.
    WrongKind,
    /// A large picture has been opening for more than 400 ms.
    Opening(SharedString),
}

/// An InfoBar shown in Home after opening a picture failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenProblem {
    /// The file or its folder does not exist.
    NotFound(SharedString),
    /// The file or clipboard could not be read.
    Unavailable(SharedString),
    /// A newer copy replaced the one Home asked for.
    ClipboardChanged,
    /// Damaged, cut off, or mislabelled file.
    Broken(SharedString),
    /// Unsupported file extension (dropped onto Home).
    UnsupportedKind(SharedString),
    /// Valid WebP file, but Windows' WebP Image Extension is missing.
    MissingWebpCodec(SharedString),
    /// Header dimensions exceed what the editor can hold.
    TooLarge {
        /// Display file name (truncated to 40 chars).
        name: SharedString,
        /// Stated pixel width.
        width: u32,
        /// Stated pixel height.
        height: u32,
    },
    /// Several files dropped at once.
    ManyFiles,
    /// Ctrl + V pressed with no picture on the clipboard (auto-dismisses after 5 s).
    NoClipboardPicture,
    /// Opening took longer than Home waits for Core.
    TimedOut(SharedString),
    /// Core was busy or could not take the open request right now.
    Busy(SharedString),
}

impl OpenProblem {
    /// Builds the matching bar from Core's [`OpenFailure`] for `name`.
    pub fn from_failure(name: SharedString, failure: OpenFailure) -> OpenProblem {
        match failure {
            OpenFailure::UnsupportedKind => OpenProblem::UnsupportedKind(name),
            OpenFailure::MissingWebpCodec => OpenProblem::MissingWebpCodec(name),
            OpenFailure::NotFound => OpenProblem::NotFound(name),
            OpenFailure::Broken => OpenProblem::Broken(name),
            OpenFailure::Unavailable => OpenProblem::Unavailable(name),
            OpenFailure::ClipboardChanged => OpenProblem::ClipboardChanged,
            OpenFailure::TooLarge { width, height } => OpenProblem::TooLarge {
                name,
                width,
                height,
            },
            OpenFailure::NoClipboardPicture => OpenProblem::NoClipboardPicture,
        }
    }

    /// InfoBar severity.
    pub fn severity(&self) -> Severity {
        match self {
            OpenProblem::ManyFiles
            | OpenProblem::NoClipboardPicture
            | OpenProblem::ClipboardChanged => Severity::Caution,
            OpenProblem::NotFound(_)
            | OpenProblem::Unavailable(_)
            | OpenProblem::Broken(_)
            | OpenProblem::UnsupportedKind(_)
            | OpenProblem::MissingWebpCodec(_)
            | OpenProblem::TooLarge { .. }
            | OpenProblem::TimedOut(_)
            | OpenProblem::Busy(_) => Severity::Critical,
        }
    }

    /// Bold title in the InfoBar.
    pub fn title(&self) -> SharedString {
        match self {
            OpenProblem::NotFound(name)
            | OpenProblem::Unavailable(name)
            | OpenProblem::Broken(name)
            | OpenProblem::TimedOut(name)
            | OpenProblem::Busy(name) => format!("Couldn\u{2019}t open {name}").into(),
            OpenProblem::UnsupportedKind(name) | OpenProblem::MissingWebpCodec(name) => {
                format!("Facet can\u{2019}t open {name}").into()
            }
            OpenProblem::TooLarge { name, .. } => format!("{name} is too large to open").into(),
            OpenProblem::ManyFiles => "Facet opens one picture at a time".into(),
            OpenProblem::ClipboardChanged => "The clipboard changed".into(),
            OpenProblem::NoClipboardPicture => "There\u{2019}s no picture on the clipboard".into(),
        }
    }

    /// Descriptive sentence in the InfoBar.
    pub fn message(&self) -> SharedString {
        match self {
            OpenProblem::NotFound(_) => "The file isn\u{2019}t there.".into(),
            OpenProblem::Broken(_) => "The file is damaged or isn\u{2019}t a picture.".into(),
            OpenProblem::UnsupportedKind(_) => "It opens PNG, JPG, BMP and WebP pictures.".into(),
            OpenProblem::MissingWebpCodec(_) => {
                "WebP pictures need Windows\u{2019} WebP Image Extension.".into()
            }
            OpenProblem::TooLarge { width, height, .. } => format!(
                "It is {} \u{00d7} {} pixels. Make it smaller, then try again.",
                format_commas(*width),
                format_commas(*height),
            )
            .into(),
            OpenProblem::ManyFiles => "Drop one of them.".into(),
            OpenProblem::ClipboardChanged => {
                "Press Ctrl + V again to paste the new picture.".into()
            }
            OpenProblem::Unavailable(_) => {
                "The picture can\u{2019}t be read right now. Try again in a moment.".into()
            }
            OpenProblem::NoClipboardPicture => "Copy one, then press Ctrl + V here.".into(),
            OpenProblem::TimedOut(_) => "It took too long to open. Try again.".into(),
            OpenProblem::Busy(_) => "Facet is busy right now. Try again in a moment.".into(),
        }
    }

    /// Whether this problem bar offers the "Open another" button.
    pub fn has_open_another(&self) -> bool {
        !matches!(
            self,
            OpenProblem::NoClipboardPicture | OpenProblem::ClipboardChanged
        )
    }
}

/// Whether `path` has one of the four picture extensions Facet opens (case-insensitive).
pub fn supported_picture_extension(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    ext.eq_ignore_ascii_case("png")
        || ext.eq_ignore_ascii_case("jpg")
        || ext.eq_ignore_ascii_case("jpeg")
        || ext.eq_ignore_ascii_case("bmp")
        || ext.eq_ignore_ascii_case("webp")
}

/// Classifies the paths currently being dragged over Home.
pub fn classify_drag(paths: &[std::path::PathBuf]) -> DragKind {
    match paths {
        [one] if supported_picture_extension(one) => DragKind::Good,
        [_, _, ..] => DragKind::Good,
        _ => DragKind::Wrong,
    }
}

/// Display name for `path`, cut to [`MAX_FILE_NAME_CHARS`] characters.
pub fn display_file_name(path: &Path) -> SharedString {
    let raw = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned());
    short_file_name(&raw).into()
}

/// Cuts `name` to at most [`MAX_FILE_NAME_CHARS`] characters, preserving a short file
/// extension (such as `.png` or `.webp`) when present.
pub fn short_file_name(name: &str) -> String {
    if name.chars().count() <= MAX_FILE_NAME_CHARS {
        return name.to_owned();
    }
    if let Some((stem, ext)) = name.rsplit_once('.') {
        let ext_len = ext.chars().count();
        if !stem.is_empty() && (1..=8).contains(&ext_len) {
            // Leave room for `\u{2026}` + `.` + `ext`.
            let keep = MAX_FILE_NAME_CHARS.saturating_sub(ext_len + 2);
            if keep > 0 {
                let prefix: String = stem.chars().take(keep).collect();
                return format!("{prefix}\u{2026}.{ext}");
            }
        }
    }
    let prefix: String = name.chars().take(MAX_FILE_NAME_CHARS - 1).collect();
    format!("{prefix}\u{2026}")
}

/// Formats `n` with ASCII thousands separators (`30,000`).
pub fn format_commas(n: u32) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Computes the drop frame's current `(x, y, w, h)` in sheet coordinates at expansion `t`
/// (`0.0` = the scene's selection rectangle, `1.0` = 13 DIP inside the sheet).
pub fn drop_frame_rect(sheet_w: f32, sheet_h: f32, block_top: f32, t: f32) -> (f32, f32, f32, f32) {
    let scene_left = ((sheet_w - crate::widgets::scene::SCENE_W) / 2.0).max(0.0);
    let from = (scene_left + 132.0, block_top + 48.0, 176.0, 112.0);
    let full = (
        DROP_INSET,
        DROP_INSET,
        (sheet_w - 2.0 * DROP_INSET).max(1.0),
        (sheet_h - 2.0 * DROP_INSET).max(1.0),
    );
    let lerp = |a: f32, b: f32| a + (b - a) * t;
    (
        lerp(from.0, full.0),
        lerp(from.1, full.1),
        lerp(from.2, full.2),
        lerp(from.3, full.3),
    )
}

/// Paints the expanding accent drop frame over the stage sheet: soft accent fill, 2 px
/// marching accent dashes (6/4), and 18 DIP corner L-arms (4 px thick, rounded ends).
pub fn paint_drop_frame(
    origin: Point<Pixels>,
    rect: (f32, f32, f32, f32),
    phase: u8,
    alpha: f32,
    p: &Palette,
    window: &mut Window,
) {
    if alpha <= 0.001 {
        return;
    }
    let (x, y, w, h) = rect;
    let stroke_colour = if p.high_contrast { p.text } else { p.accent };
    let mut accent = stroke_colour;
    accent.a *= alpha;

    // 1. Soft accent fill inside the frame (omitted in High Contrast so text contrast stays pure).
    if !p.high_contrast {
        let mut wash = p.accent_soft;
        wash.a *= alpha;
        let area = Bounds::new(origin + point(px(x), px(y)), size(px(w), px(h)));
        window.paint_quad(fill(area, wash).corner_radii(px(RADIUS_CONTROL)));
    }

    // 2. 2 px marching dashed outline (6 DIP dash, 4 DIP gap, clockwise).
    paint_rect_dashes(
        origin,
        (x, y, w, h),
        phase % DROP_DASH_PERIOD,
        accent,
        window,
    );

    // 3. Four corner L-arms: 18 DIP arms, 4 px thick, rounded caps.
    paint_corner_arms(origin, (x, y, w, h), accent, window);
}

fn paint_rect_dashes(
    origin: Point<Pixels>,
    (rx, ry, w, h): (f32, f32, f32, f32),
    phase: u8,
    colour: Hsla,
    window: &mut Window,
) {
    let t = DROP_STROKE;
    let perimeter = 2.0 * (w + h);
    if perimeter <= 0.0 {
        return;
    }
    let piece = |from: f32, to: f32| -> Bounds<Pixels> {
        let (x, y, pw, ph) = if from < w {
            (from, 0.0, to - from, t)
        } else if from < w + h {
            (w - t, from - w, t, to - from)
        } else if from < 2.0 * w + h {
            (2.0 * w + h - to, h - t, to - from, t)
        } else {
            (0.0, perimeter - to, t, to - from)
        };
        Bounds::new(origin + point(px(rx + x), px(ry + y)), size(px(pw), px(ph)))
    };
    let corners = [w, w + h, 2.0 * w + h, perimeter];
    let mut start = f32::from(phase) - f32::from(DROP_DASH_PERIOD);
    while start < perimeter {
        let (mut a, b) = (start.max(0.0), (start + DROP_DASH).min(perimeter));
        while a < b {
            let corner = corners
                .iter()
                .copied()
                .find(|c| *c > a)
                .unwrap_or(perimeter);
            let end = b.min(corner);
            window.paint_quad(fill(piece(a, end), colour));
            a = end;
        }
        start += f32::from(DROP_DASH_PERIOD);
    }
}

fn paint_corner_arms(
    origin: Point<Pixels>,
    (x, y, w, h): (f32, f32, f32, f32),
    colour: Hsla,
    window: &mut Window,
) {
    let arm = DROP_CORNER_ARM.min(w * 0.45).min(h * 0.45);
    let t = DROP_CORNER_THICK;
    let half = t / 2.0;
    let inset = DROP_STROKE / 2.0;
    let r = px(half);
    let mut draw = |bx: f32, by: f32, bw: f32, bh: f32| {
        let quad = Bounds::new(origin + point(px(bx), px(by)), size(px(bw), px(bh)));
        window.paint_quad(fill(quad, colour).corner_radii(r));
    };
    // Center each 4 px corner arm on the 2 px dashed outline's centerline (1 px inside/outside).
    let (cx0, cy0) = (x + inset, y + inset);
    let (cx1, cy1) = (x + w - inset, y + h - inset);
    let span = arm + t;
    // Top-left
    draw(cx0 - half, cy0 - half, span, t);
    draw(cx0 - half, cy0 - half, t, span);
    // Top-right
    draw(cx1 - arm - half, cy0 - half, span, t);
    draw(cx1 - half, cy0 - half, t, span);
    // Bottom-right
    draw(cx1 - arm - half, cy1 - half, span, t);
    draw(cx1 - half, cy1 - arm - half, t, span);
    // Bottom-left
    draw(cx0 - half, cy1 - half, span, t);
    draw(cx0 - half, cy1 - arm - half, t, span);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cuts_long_file_names_to_forty_chars_keeping_extension() {
        assert_eq!(short_file_name("Panorama.png"), "Panorama.png");
        let long = "a_very_long_vacation_panorama_photograph_from_summer_2026.webp";
        let cut = short_file_name(long);
        assert_eq!(cut.chars().count(), 40);
        assert!(cut.ends_with("\u{2026}.webp"), "{cut}");
        let no_ext = "x".repeat(55);
        let cut_no_ext = short_file_name(&no_ext);
        assert_eq!(cut_no_ext.chars().count(), 40);
        assert!(cut_no_ext.ends_with('\u{2026}'));
    }

    #[test]
    fn formats_problem_strings_to_match_mockup() {
        let broken = OpenProblem::Broken("Cut off.jpg".into());
        assert_eq!(broken.severity(), Severity::Critical);
        assert_eq!(broken.title(), "Couldn\u{2019}t open Cut off.jpg");
        assert_eq!(
            broken.message(),
            "The file is damaged or isn\u{2019}t a picture."
        );
        assert!(broken.has_open_another());

        let missing = OpenProblem::from_failure("gone.png".into(), OpenFailure::NotFound);
        assert_eq!(missing.severity(), Severity::Critical);
        assert_eq!(missing.title(), "Couldn\u{2019}t open gone.png");
        assert_eq!(missing.message(), "The file isn\u{2019}t there.");
        assert!(missing.has_open_another());

        let kind = OpenProblem::UnsupportedKind("Notes.txt".into());
        assert_eq!(kind.severity(), Severity::Critical);
        assert_eq!(kind.title(), "Facet can\u{2019}t open Notes.txt");
        assert_eq!(kind.message(), "It opens PNG, JPG, BMP and WebP pictures.");
        assert!(kind.has_open_another());

        let big = OpenProblem::TooLarge {
            name: "Poster.webp".into(),
            width: 30_000,
            height: 20_000,
        };
        assert_eq!(big.severity(), Severity::Critical);
        assert_eq!(big.title(), "Poster.webp is too large to open");
        assert_eq!(
            big.message(),
            "It is 30,000 \u{00d7} 20,000 pixels. Make it smaller, then try again."
        );
        assert!(big.has_open_another());

        let many = OpenProblem::ManyFiles;
        assert_eq!(many.severity(), Severity::Caution);
        assert_eq!(many.title(), "Facet opens one picture at a time");
        assert_eq!(many.message(), "Drop one of them.");
        assert!(many.has_open_another());

        let none = OpenProblem::NoClipboardPicture;
        assert_eq!(none.severity(), Severity::Caution);
        assert_eq!(none.title(), "There\u{2019}s no picture on the clipboard");
        assert_eq!(none.message(), "Copy one, then press Ctrl + V here.");
        assert!(!none.has_open_another());
    }
}
