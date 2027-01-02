//! An open card follows Windows' look.
use super::*;

/// `msg` may have changed Windows' theme, accent colour, contrast theme or animations: an
/// open card follows, and its time on screen stays as it was.
pub(super) fn refresh(inner: &mut Inner, hwnd: HWND, msg: u32, lparam: isize) {
    let was_stale = inner.stale;
    if msg == WM_SETTINGCHANGE {
        set_motion(inner, animations_enabled());
    }
    let (changed, contrast) = crate::look_changed(msg, lparam, &mut inner.contrast_seen);
    if changed {
        update_palette(inner, contrast);
    }
    if !was_stale && inner.stale {
        crate::wake_for_look(hwnd);
    }
}

fn update_palette(inner: &mut Inner, contrast: bool) {
    let dark = is_dark_mode();
    let accent = accent_color_for_theme(dark);
    let fit = inner
        .host
        .as_mut()
        .and_then(|h| h.fit(inner.layout.card, dark).ok());
    let surface = fit.unwrap_or(inner.surface);
    if contrast || (dark, accent, surface) != (inner.dark, inner.accent, inner.surface) {
        (inner.dark, inner.accent, inner.surface) = (dark, accent, surface);
        if let Some(old) = inner.replacing.as_mut() {
            (old.dark, old.accent) = (dark, accent);
        }
        inner.stale = true;
    }
}

fn set_motion(inner: &mut Inner, on: bool) {
    if inner.animate == on {
        return;
    }
    inner.animate = on;
    inner.tip.motion.set_enabled(on);
    if !on {
        inner.picture_since = None;
        inner.tip.moving = false;
        inner.looks = PreviewLooks::default();
        inner.looks_moving = false;
        sync_looks(inner);
        inner.stale = true;
    }
}
