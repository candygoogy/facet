//! The text cases on `pattern.exe --text`: Quick markup on, a zone
//! over exactly the pattern's patch of text, then Scan text and its tools. Each case waits
//! for snip's log line [`SCAN_DONE`], which carries the number of QR chips shown, before it
//! goes on. Auto-save is off, so nothing is written to the Screenshots folder.

use std::time::{Duration, Instant};

use snip_e2e::sys;
use snip_e2e::text_patch::{EMAIL, LINES, PHONE, QR_QUIET_MODULES, QR_URL, TextPatch, text_patch};
use snip_geometry::{Point, Rect, dip_to_px};
use snip_render::{ControlId, TextTools};

use super::{
    CLIPBOARD_LIMIT, Ctx, centre_of, clean_screenshots, click, clipboard_picture, drag, line,
    overlay_toolbar, trigger_and_wait_for_overlay, wait, wait_idle,
};

/// How long a scan may take from the click on Scan text to its log line: the read-back and
/// the recognition of the patch, with room for a debug build of snip (`--debug`).
const SCAN_LIMIT: Duration = Duration::from_secs(5);

/// The line snip logs once a scan's result is in, with `qr_chips=<count>`.
const SCAN_DONE: &[&str] = &["overlay: scan done"];

/// How long copied text may take to reach the clipboard.
const TEXT_LIMIT: Duration = Duration::from_secs(2);

/// How often the clipboard is looked at while waiting for its text: seldom enough not to
/// hold the clipboard open while snip writes to it.
const POLL: Duration = Duration::from_millis(50);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum TextCase {
    /// Scan text, then Copy all text: the clipboard's text holds the patch's three lines.
    CopyAll,
    /// Scan text, Quick redact at once (it waits for the scan), Ctrl+C: the e-mail
    /// address and the phone number are black in the copied picture.
    QuickRedact,
    /// Scan text, then the QR code's chip's Copy: the clipboard's text is the code's URL.
    QrCopy,
}

impl TextCase {
    pub(super) const ALL: [TextCase; 3] =
        [TextCase::CopyAll, TextCase::QuickRedact, TextCase::QrCopy];

    pub(super) fn name(self) -> &'static str {
        match self {
            TextCase::CopyAll => "text-copy-all",
            TextCase::QuickRedact => "text-quick-redact",
            TextCase::QrCopy => "text-qr-copy",
        }
    }
}

/// The layout of `pattern.exe --text` on the primary monitor, or why the text cases cannot
/// run on this PC.
pub(super) fn patch(ctx: &Ctx) -> Result<TextPatch, String> {
    let primary = ctx.primary().bounds;
    let t = text_patch(primary).map_err(|_| "the URL does not fit a QR code".to_owned())?;
    let p = t.patch;
    if p.left < primary.left
        || p.top < primary.top
        || p.right > primary.right
        || p.bottom > primary.bottom
    {
        return Err(format!(
            "the text patch {p:?} does not fit the primary monitor {primary:?}"
        ));
    }
    for part in [EMAIL, PHONE] {
        if t.ink_box(part).is_none() {
            return Err(format!("the ink of {part:?} cannot be measured (GDI)"));
        }
    }
    Ok(t)
}

/// Runs `case`; whatever happens, the overlay is closed with Esc afterwards (with Quick
/// markup on, Esc keeps nothing) and the Screenshots folder emptied.
pub(super) fn run_text_case(
    ctx: &Ctx,
    pid: u32,
    t: &TextPatch,
    case: TextCase,
) -> Result<(), String> {
    let result = text_case(ctx, pid, t, case);
    let closed = close_overlay(pid);
    clean_screenshots(&ctx.shots);
    match (result, closed) {
        (Err(e), _) => Err(e),
        (Ok(()), false) => Err("the overlay did not close on Esc".to_owned()),
        (Ok(()), true) => Ok(()),
    }
}

fn text_case(ctx: &Ctx, pid: u32, t: &TextPatch, case: TextCase) -> Result<(), String> {
    ctx.write_settings_with("rectangle", true, false, false)?;
    wait_idle(pid);
    trigger_and_wait_for_overlay(ctx, pid, true)?;
    let bounds = t.patch;
    // The selection's release, and each click's after it, are handled before the next
    // input: the toolbar is up, then Scan text mode on.
    drag(&line(
        (bounds.left, bounds.top),
        (bounds.right - 1, bounds.bottom - 1),
    ))?;
    let m = ctx.primary().clone();
    let before = ctx.log.count(SCAN_DONE);
    click_tool(&m, bounds, TextTools::Off, ControlId::ScanText)?;
    if case == TextCase::QuickRedact {
        // Scan text mode shows Quick redact; clicked while the scan runs, it covers what
        // the scan finds once its result is in.
        click_tool(&m, bounds, TextTools::On, ControlId::QuickRedact)?;
    }
    let chips = wait_for_scan(ctx, before)?;
    // The overlay logs the line as it takes the result in, and lays out the words and the
    // chips, and makes the redactions, before it handles any other input: what follows
    // finds them there.
    match case {
        TextCase::CopyAll => copy_all(pid, &m, bounds),
        TextCase::QuickRedact => quick_redact(pid, t),
        TextCase::QrCopy => qr_copy(ctx, pid, &m, t, chips),
    }
}

/// Copy all text: every line of the patch is in the clipboard's text (case and whitespace
/// aside), and the overlay stays.
fn copy_all(pid: u32, m: &snip_geometry::Monitor, bounds: Rect) -> Result<(), String> {
    let before = sys::clipboard_sequence();
    click_tool(m, bounds, TextTools::On, ControlId::CopyAllText)?;
    wait::clipboard_change(before, TEXT_LIMIT)
        .map_err(|e| format!("no text on the clipboard after Copy all text: {e}"))?;
    let text = clipboard_text(TEXT_LIMIT).ok_or("no text on the clipboard after Copy all text")?;
    let got = squeeze(&text);
    let missing: Vec<&str> = LINES
        .iter()
        .copied()
        .filter(|l| !got.contains(&squeeze(l)))
        .collect();
    if !missing.is_empty() {
        return Err(format!("the copied text {text:?} lacks {missing:?}"));
    }
    if !sys::any_visible(pid, "snip-overlay") {
        return Err("the overlay closed after Copy all text".to_owned());
    }
    Ok(())
}

/// Ctrl+C after Quick redact: in the copied picture every pixel of the e-mail address's and
/// the phone number's ink boxes ([`TextPatch::ink_box`]) is black.
fn quick_redact(pid: u32, t: &TextPatch) -> Result<(), String> {
    sys::press_ctrl(u16::from(b'C'));
    if !sys::wait_for(Duration::from_secs(2), || {
        !sys::any_visible(pid, "snip-overlay")
    }) {
        return Err("the overlay did not close on Ctrl+C".to_owned());
    }
    let clip = clipboard_picture(CLIPBOARD_LIMIT)?;
    let bounds = t.patch;
    if clip.size != bounds.size() {
        return Err(format!(
            "clipboard: size {:?}, expected {:?}",
            clip.size,
            bounds.size()
        ));
    }
    for (what, part) in [("e-mail address", EMAIL), ("phone number", PHONE)] {
        let ink = t.ink_box(part).ok_or("an ink box cannot be measured")?;
        let (mut wrong, mut first) = (0u32, None);
        for y in ink.top..ink.bottom {
            for x in ink.left..ink.right {
                let px = clip.pixel((x - bounds.left) as u32, (y - bounds.top) as u32);
                if px != Some([0, 0, 0, 255]) {
                    wrong += 1;
                    first.get_or_insert((x, y, px));
                }
            }
        }
        if let Some((x, y, px)) = first {
            return Err(format!(
                "{wrong} of {} pixels of the {what}'s ink box {ink:?} are not black; the \
                 first at {x},{y} of the screen is {px:?}",
                ink.width() * ink.height()
            ));
        }
    }
    Ok(())
}

/// The QR code's chip, laid out as the overlay lays it out from the code's rectangle and
/// the toolbar ([`snip_render::place_qr_row`]), and its Copy: the clipboard's text is the code's URL, and the overlay stays.
fn qr_copy(
    ctx: &Ctx,
    pid: u32,
    m: &snip_geometry::Monitor,
    t: &TextPatch,
    chips: usize,
) -> Result<(), String> {
    if chips != 1 {
        return Err(format!("{chips} QR chips shown, expected 1"));
    }
    // The detector reports the code without its quiet zone.
    let quiet = QR_QUIET_MODULES * t.qr_module_px;
    let code = Rect {
        left: t.qr.left + quiet,
        top: t.qr.top + quiet,
        right: t.qr.right - quiet,
        bottom: t.qr.bottom - quiet,
    };
    let (cx, cy) = centre_of(code);
    let monitor = ctx.layout.nearest(Point { x: cx, y: cy });
    let mut chips = [snip_render::qr_chip(
        code,
        monitor.bounds,
        monitor.scale_percent,
        snip_text::qr_label(QR_URL),
        snip_text::qr_kind(QR_URL),
        0,
    )];
    // In a row by the toolbar, as the overlay lines them up.
    let bar = overlay_toolbar(m, t.patch, TextTools::On);
    let (bx, by) = centre_of(bar.rect);
    let on = ctx.layout.nearest(Point { x: bx, y: by });
    snip_render::place_qr_row(
        &mut chips,
        bar.rect,
        t.patch,
        on.bounds,
        dip_to_px(snip_render::TOOLBAR_GAP_DIP, on.scale_percent),
    );
    let copy = chips[0].copy.rect;
    // The toolbar lies over chips: a click there would reach it instead.
    if bar.rect.intersect(&copy).is_some() {
        return Err(format!(
            "the chip's Copy {copy:?} lies under the toolbar {:?}",
            bar.rect
        ));
    }
    let (x, y) = centre_of(copy);
    let before = sys::clipboard_sequence();
    click(x, y)?;
    wait::clipboard_change(before, TEXT_LIMIT)
        .map_err(|e| format!("no text on the clipboard after the chip's Copy: {e}"))?;
    let text =
        clipboard_text(TEXT_LIMIT).ok_or("no text on the clipboard after the chip's Copy")?;
    if text != QR_URL {
        return Err(format!("clipboard text {text:?}, wanted {QR_URL:?}"));
    }
    if !sys::any_visible(pid, "snip-overlay") {
        return Err("the overlay closed after the chip's Copy".to_owned());
    }
    Ok(())
}

/// Clicks the Quick markup toolbar's `id` as it shows with `tools` for a selection of
/// `bounds`; returns once the overlay has handled the release.
fn click_tool(
    m: &snip_geometry::Monitor,
    bounds: Rect,
    tools: TextTools,
    id: ControlId,
) -> Result<(), String> {
    let r = overlay_toolbar(m, bounds, tools)
        .controls
        .iter()
        .find(|c| c.id == id)
        .map(|c| c.rect)
        .ok_or_else(|| format!("no {id:?} on the toolbar"))?;
    let (x, y) = centre_of(r);
    click(x, y)
}

/// Waits for one more [`SCAN_DONE`] line than the `before` there were; the number of QR
/// chips it says were shown.
fn wait_for_scan(ctx: &Ctx, before: usize) -> Result<usize, String> {
    let last = ctx
        .log
        .wait_for_more(SCAN_DONE, before, SCAN_LIMIT)
        .map_err(|_| {
            format!(
                "no {:?} in Facet's log within {} s: does text recognition work on this PC \
                 (an OCR language installed)?",
                SCAN_DONE[0],
                SCAN_LIMIT.as_secs()
            )
        })?;
    last.split("qr_chips=")
        .nth(1)
        .and_then(|rest| rest.split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|n| n.parse().ok())
        .ok_or_else(|| format!("no chip count in the log line {last:?}"))
}

/// The clipboard's text once there is some, within `limit`.
fn clipboard_text(limit: Duration) -> Option<String> {
    let end = Instant::now() + limit;
    loop {
        if let Some(text) = snip_output::read_text().filter(|t| !t.is_empty()) {
            return Some(text);
        }
        if Instant::now() >= end {
            return None;
        }
        std::thread::sleep(POLL);
    }
}

/// `s` in lower case without whitespace, for comparing recognised text.
fn squeeze(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Closes the overlay with Esc, if it is open (twice: the first may only close a flyout).
fn close_overlay(pid: u32) -> bool {
    for _ in 0..2 {
        if !sys::any_visible(pid, "snip-overlay") {
            return true;
        }
        sys::press_key(0x1B);
        if sys::wait_for(Duration::from_secs(2), || {
            !sys::any_visible(pid, "snip-overlay")
        }) {
            return true;
        }
    }
    false
}
