//! Windows' contrast themes (High Contrast) for everything this crate paints.
//!
//! One source for the whole process: [`refresh`] reads whether a contrast theme is on and
//! its system colours (`SPI_GETHIGHCONTRAST`, `GetSysColor`) and keeps them; painting only
//! reads what is kept ([`is_on`], the theme the bars' [`crate::controls`] get from their
//! `theme`), never the system. Call [`refresh`] once at start-up and again when a top-level
//! window gets `WM_SETTINGCHANGE`, `WM_SYSCOLORCHANGE` or `WM_THEMECHANGED`; the next frame
//! of every surface paints with the new colours. Each change counts a [`generation`]: a
//! window keeps the one it painted with and, hearing those messages ([`heard`]), repaints
//! when the kept one is newer, whichever window refreshed it first.
//!
//! With a contrast theme on, the surfaces follow Fluent's contrast rules: solid fills in
//! Window, no acrylic and no shadows, borders and text in WindowText, hovered, checked and
//! accent parts in Highlight with HighlightText on them, disabled parts in GrayText, the
//! focus visual always in WindowText.

use std::ptr::null_mut;
use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};

pub use snip_win::HighContrastColors;
use windows::Win32::UI::WindowsAndMessaging::{
    WM_SETTINGCHANGE, WM_SYSCOLORCHANGE, WM_THEMECHANGED,
};

use crate::controls::paint::{Theme, contrast_theme};

/// The kept contrast theme and how many times it changed.
static KEPT: Kept = Kept::new();

/// A kept contrast theme: the process has one ([`KEPT`]); tests make their own.
struct Kept {
    /// The theme, or null while none is on. Each theme made is leaked: they are few (one
    /// per change of the system's colours) and small, and painting holds `&'static`
    /// references to them.
    theme: AtomicPtr<Theme>,
    /// Counts the changes of `theme` ([`generation`]).
    generation: AtomicU32,
}

impl Kept {
    const fn new() -> Kept {
        Kept {
            theme: AtomicPtr::new(null_mut()),
            generation: AtomicU32::new(0),
        }
    }
}

/// A contrast theme's system colours, each `[b, g, r, a]` (opaque), as painting uses them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Contrast {
    /// `COLOR_WINDOW`: every surface's fill.
    pub window: [u8; 4],
    /// `COLOR_WINDOWTEXT`: text, icons, borders and dividers.
    pub text: [u8; 4],
    /// `COLOR_HIGHLIGHT`: hovered, pressed, checked and selected parts, and the accent.
    pub highlight: [u8; 4],
    /// `COLOR_HIGHLIGHTTEXT`: text and icons on [`Contrast::highlight`].
    pub highlight_text: [u8; 4],
    /// `COLOR_GRAYTEXT`: disabled text and icons.
    pub gray: [u8; 4],
    /// `COLOR_HOTLIGHT`: links.
    pub hotlight: [u8; 4],
    /// `COLOR_BTNFACE`: a standard button's fill.
    pub button: [u8; 4],
    /// `COLOR_BTNTEXT`: a standard button's text and border.
    pub button_text: [u8; 4],
}

impl Contrast {
    /// The colours of `hc` as painting uses them.
    pub fn from_system(hc: &HighContrastColors) -> Contrast {
        let bgra = |[r, g, b]: [u8; 3]| [b, g, r, 0xff];
        Contrast {
            window: bgra(hc.window),
            text: bgra(hc.window_text),
            highlight: bgra(hc.highlight),
            highlight_text: bgra(hc.highlight_text),
            gray: bgra(hc.gray_text),
            hotlight: bgra(hc.hotlight),
            button: bgra(hc.btn_face),
            button_text: bgra(hc.btn_text),
        }
    }

    /// Whether the theme's surfaces are dark (Window darker than mid grey): for the few
    /// choices made by brightness, as the glyph of a dark or light theme.
    pub fn dark(&self) -> bool {
        let [b, g, r, _] = self.window.map(u32::from);
        // Rec. 601 luma, 0 to 255 000.
        r * 299 + g * 587 + b * 114 < 128_000
    }
}

/// Reads whether a contrast theme is on and its colours, and keeps them for painting.
/// Returns whether what is kept changed. A few microseconds: call it at start-up and on
/// the system's change messages, never per frame or between a key and the first frame.
pub fn refresh() -> bool {
    set(snip_win::high_contrast_colors().map(|hc| Contrast::from_system(&hc)))
}

/// For a window procedure: on `WM_SETTINGCHANGE`, `WM_SYSCOLORCHANGE` or
/// `WM_THEMECHANGED` (what Windows sends top-level windows when a contrast theme is turned
/// on, off or changed), [`refresh`]es and returns whether the kept theme is another than
/// the one the window last painted with: `seen`, its [`generation`] then, which this
/// updates. So every window hears the change, not only the first to refresh. False for
/// any other message, without a system call.
pub fn heard(msg: u32, seen: &mut u32) -> bool {
    heard_in(&KEPT, msg, seen, refresh)
}

fn heard_in(kept: &Kept, msg: u32, seen: &mut u32, refresh: impl FnOnce() -> bool) -> bool {
    if !matches!(msg, WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED) {
        return false;
    }
    refresh();
    let now = kept.generation.load(Ordering::Acquire);
    std::mem::replace(seen, now) != now
}

/// How many times the kept theme has changed: a window that paints with it keeps this
/// and passes it to [`heard`]. One atomic load.
#[inline]
pub fn generation() -> u32 {
    KEPT.generation.load(Ordering::Acquire)
}

/// Windows' accent shade for theme `dark` ([`snip_win::accent_color_for_theme`]), or
/// Highlight while a contrast theme is on (without asking Windows).
pub fn accent_for_theme(dark: bool) -> [u8; 4] {
    current().map_or_else(|| snip_win::accent_color_for_theme(dark), |c| c.highlight)
}

/// Keeps `contrast` (`None`: no contrast theme) for painting, as [`refresh`] does with
/// the system's; for tests, with a fixed palette. Returns whether it changed.
pub fn set(contrast: Option<Contrast>) -> bool {
    set_in(&KEPT, contrast)
}

fn set_in(kept: &Kept, contrast: Option<Contrast>) -> bool {
    if theme_in(kept).and_then(|t| t.contrast) == contrast {
        return false;
    }
    let made = contrast.map_or(null_mut(), |c| Box::into_raw(Box::new(contrast_theme(c))));
    kept.theme.store(made, Ordering::Release);
    kept.generation.fetch_add(1, Ordering::AcqRel);
    true
}

/// The contrast theme's colours, if one is on.
pub fn current() -> Option<Contrast> {
    theme().and_then(|t| t.contrast)
}

/// Whether a contrast theme is on: one atomic load.
#[inline]
pub fn is_on() -> bool {
    !KEPT.theme.load(Ordering::Relaxed).is_null()
}

/// The accent to paint with: Highlight while a contrast theme is on, else `accent`.
#[inline]
pub fn accent(accent: [u8; 4]) -> [u8; 4] {
    current().map_or(accent, |c| c.highlight)
}

/// The kept contrast theme, if one is on.
#[inline]
pub(crate) fn theme() -> Option<&'static Theme> {
    theme_in(&KEPT)
}

#[inline]
fn theme_in(kept: &Kept) -> Option<&'static Theme> {
    let t = kept.theme.load(Ordering::Acquire);
    // SAFETY: a non-null pointer here came from `Box::into_raw` in `set` and is never
    // freed, so it stays valid and unchanged for the rest of the process.
    (!t.is_null()).then(|| unsafe { &*t })
}

/// Windows' "Night sky" contrast theme, for tests and pictures.
pub const NIGHT_SKY: Contrast = Contrast {
    window: [0x00, 0x00, 0x00, 0xff],
    text: [0xff, 0xff, 0xff, 0xff],
    highlight: [0xfd, 0xb4, 0xd6, 0xff],
    highlight_text: [0x2b, 0x2b, 0x2b, 0xff],
    gray: [0xa6, 0xa6, 0xa6, 0xff],
    hotlight: [0xff, 0x80, 0x80, 0xff],
    button: [0x00, 0x00, 0x00, 0xff],
    button_text: [0xff, 0xff, 0xff, 0xff],
};

/// Windows' "Desert" contrast theme (light), for tests and pictures.
pub const DESERT: Contrast = Contrast {
    window: [0xef, 0xfa, 0xff, 0xff],
    text: [0x3d, 0x3d, 0x3d, 0xff],
    highlight: [0x09, 0x39, 0x90, 0xff],
    highlight_text: [0xef, 0xfa, 0xff, 0xff],
    gray: [0x67, 0x67, 0x67, 0xff],
    hotlight: [0x75, 0x5e, 0x1c, 0xff],
    button: [0xef, 0xfa, 0xff, 0xff],
    button_text: [0x3d, 0x3d, 0x3d, 0xff],
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_colours_become_bgra_and_brightness_picks_dark() {
        let hc = HighContrastColors {
            window: [0x00, 0x00, 0x00],
            window_text: [0xff, 0xff, 0xff],
            highlight: [0xd6, 0xb4, 0xfd],
            highlight_text: [0x2b, 0x2b, 0x2b],
            gray_text: [0xa6, 0xa6, 0xa6],
            hotlight: [0x80, 0x80, 0xff],
            btn_face: [0x00, 0x00, 0x00],
            btn_text: [0xff, 0xff, 0xff],
            face_3d: [0x00, 0x00, 0x00],
        };
        let c = Contrast::from_system(&hc);
        assert_eq!(c, NIGHT_SKY);
        assert!(c.dark());
        assert!(!DESERT.dark());
    }

    #[test]
    fn contrast_theme_maps_roles() {
        let t = contrast_theme(NIGHT_SKY);
        assert_eq!(t.contrast, Some(NIGHT_SKY));
        assert_eq!(
            (t.solid, t.stroke, t.icon),
            (NIGHT_SKY.window, NIGHT_SKY.text, NIGHT_SKY.text)
        );
        assert_eq!(
            (t.hover, t.icon_disabled),
            (NIGHT_SKY.highlight, NIGHT_SKY.gray)
        );
        assert!(t.shadow.iter().all(|s| s.2[3] == 0), "no shadows");
        assert_eq!(t.focus, (NIGHT_SKY.text, NIGHT_SKY.window));
        assert!(t.dark, "follows the Window colour");
        assert!(!contrast_theme(DESERT).dark);
    }

    #[test]
    fn kept_theme_changes_only_when_the_colours_do() {
        // A slot of its own: the process's is left alone for the other tests.
        let slot = Kept::new();
        assert!(theme_in(&slot).is_none());
        assert!(set_in(&slot, Some(NIGHT_SKY)));
        assert!(
            !set_in(&slot, Some(NIGHT_SKY)),
            "the same colours change nothing"
        );
        assert_eq!(theme_in(&slot).and_then(|t| t.contrast), Some(NIGHT_SKY));
        assert!(set_in(&slot, Some(DESERT)));
        assert_eq!(theme_in(&slot).and_then(|t| t.contrast), Some(DESERT));
        assert!(set_in(&slot, None));
        assert!(theme_in(&slot).is_none());
        assert!(!set_in(&slot, None));
    }

    /// Windows sends the change to every top-level window; only the first to hear it finds
    /// the system's colours new, yet each window repaints once, and only once.
    #[test]
    fn every_window_hears_a_contrast_change_not_only_the_first() {
        let kept = Kept::new();
        let (mut first, mut second) = (0, 0);
        let refresh = || set_in(&kept, Some(NIGHT_SKY));
        assert!(heard_in(&kept, WM_SETTINGCHANGE, &mut first, refresh));
        // Its refresh finds nothing new: the first already kept the colours.
        assert!(heard_in(&kept, WM_SYSCOLORCHANGE, &mut second, refresh));
        assert!(!heard_in(&kept, WM_THEMECHANGED, &mut first, refresh));
        assert!(!heard_in(&kept, WM_SETTINGCHANGE, &mut second, refresh));
        // Another message does not refresh.
        let mut third = 0;
        assert!(!heard_in(&kept, 0x0200, &mut third, || unreachable!()));
        assert_eq!(third, 0);
    }
}
