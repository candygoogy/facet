//! The border round the part of a scrolling capture: the recording border (2 DIPs of accent
//! just outside the part, inside the monitor's edge where the part reaches it), in a
//! see-through window of its own. The pointer goes through it, it is never activated and
//! never in a capture. It fades in when the run starts and out when it ends, evenly over
//! the recording border's time.
//!
//! The same window holds the preview rail: a thin strip beside the border (right of it, or
//! left where the monitor ends on the right) that shows how much of the page has been taken
//! and where the part is now.

use std::time::Instant;

use snip_geometry::{Rect, dip_to_px};
use snip_render::contrast::accent_for_theme;
use snip_render::window::transient;
use snip_render::{
    BORDER_FADE_MS, BORDER_REACH_PX, Renderer, SCROLL_RAIL_DIP, SCROLL_RAIL_GAP_DIP, ScrollRail,
    Target, border_rect, paint_border, paint_scroll_rail,
};
use snip_win::{WinError, animations_enabled, is_dark_mode, on_top};
use windows::Win32::Foundation::{
    ERROR_CLASS_ALREADY_EXISTS, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassExW, SW_HIDE, ShowWindow,
    WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{PCWSTR, w};

const CLASS: PCWSTR = w!("snip.scrollborder");
const NAME: PCWSTR = w!("Scrolling capture border");

/// Where the window goes and what is where inside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Place {
    /// The window, physical pixels on the virtual desktop.
    pub window: Rect,
    /// The border's rectangle (for `paint_border`), in the window's coordinates.
    pub ring: Rect,
    /// The preview rail's strip, in the window's coordinates; `None` where the monitor
    /// leaves no room for it on either side.
    pub track: Option<Rect>,
}

/// The border's and the rail's place for the part `zone` on `monitor`. The border sits
/// just outside the part, each side pulled inside the monitor where it would leave it, as
/// the recording border does; the window reaches [`BORDER_REACH_PX`] past it for the
/// hairline. The rail is as tall as the border, [`SCROLL_RAIL_GAP_DIP`] to its right, or to
/// its left when the monitor ends there.
pub(crate) fn place(zone: Rect, monitor: Rect, scale_percent: u32) -> Place {
    let r = border_rect(zone, scale_percent);
    let reach = BORDER_REACH_PX;
    let ring = Rect {
        left: r.left.max(monitor.left + reach),
        top: r.top.max(monitor.top + reach),
        right: r.right.min(monitor.right - reach),
        bottom: r.bottom.min(monitor.bottom - reach),
    };
    let (width, gap) = (
        dip_to_px(SCROLL_RAIL_DIP, scale_percent),
        dip_to_px(SCROLL_RAIL_GAP_DIP, scale_percent),
    );
    // The view's frame and the waiting tick reach a rail's width past the strip.
    let margin = width + 3;
    let strip = |left: i32| Rect {
        left,
        top: ring.top,
        right: left + width,
        bottom: ring.bottom,
    };
    let track = Some(strip(ring.right + gap))
        .filter(|t| t.right + margin <= monitor.right)
        .or_else(|| {
            Some(strip(ring.left - gap - width)).filter(|t| t.left - margin >= monitor.left)
        });
    let mut window = Rect {
        left: ring.left - reach,
        top: ring.top - reach,
        right: ring.right + reach,
        bottom: ring.bottom + reach,
    };
    if let Some(t) = track {
        window.left = window.left.min(t.left - margin);
        window.right = window.right.max(t.right + margin);
    }
    Place {
        window,
        ring: ring.translate(-window.left, -window.top),
        track: track.map(|t| t.translate(-window.left, -window.top)),
    }
}

/// The border's opacity `ms` after it began to show (`shown`) or to leave, from `from`:
/// evenly over [`BORDER_FADE_MS`], at once without animations; and whether it is there.
pub(crate) fn fade(shown: bool, from: f32, ms: u64, animate: bool) -> (f32, bool) {
    let t = if animate {
        (ms as f32 / BORDER_FADE_MS as f32).min(1.0)
    } else {
        1.0
    };
    let to = if shown { 1.0 } else { 0.0 };
    (from + (to - from) * t, t >= 1.0)
}

/// The border's window. Dropping it closes the window at once.
pub(crate) struct ScrollBorder {
    hwnd: HWND,
    /// Released before the window goes.
    target: Option<Target>,
    place: Place,
    scale_percent: u32,
    accent: [u8; 4],
    /// What the rail shows; nothing until the run tells.
    rail: Option<ScrollRail>,
    /// The rail changed: the window is painted again at the next frame.
    stale: bool,
    shown: bool,
    from: f32,
    since: Instant,
    opacity: f32,
    animate: bool,
    /// Faded out and hidden.
    gone: bool,
}

impl ScrollBorder {
    /// Shows the border round `zone` on the monitor `monitor` at `scale_percent`, fading in.
    pub(crate) fn show(
        renderer: &Renderer,
        zone: Rect,
        monitor: Rect,
        scale_percent: u32,
    ) -> Result<ScrollBorder, WinError> {
        let place = place(zone, monitor, scale_percent);
        let hwnd = create(place.window)?;
        let target = match renderer.for_paced_window(hwnd.0 as isize, true) {
            Ok(t) => t,
            Err(e) => {
                // SAFETY: our window, made above on this thread, never shown.
                let _ = unsafe { DestroyWindow(hwnd) };
                return Err(e);
            }
        };
        let animate = animations_enabled();
        let (opacity, _) = fade(true, 0.0, 0, animate);
        // From here on dropping the border takes the window down.
        let mut border = ScrollBorder {
            hwnd,
            target: Some(target),
            place,
            scale_percent,
            accent: accent_for_theme(is_dark_mode()),
            rail: None,
            stale: false,
            shown: true,
            from: 0.0,
            since: Instant::now(),
            opacity,
            animate,
            gone: false,
        };
        border.paint()?;
        transient::set_opacity(hwnd, opacity);
        transient::show(hwnd);
        Ok(border)
    }

    /// Paints the border and, once the run has told where it is, the rail.
    fn paint(&mut self) -> Result<(), WinError> {
        self.stale = false;
        let Some(target) = self.target.as_mut() else {
            return Ok(());
        };
        let _ = target.frame_ready();
        let (place, scale, accent, rail) = (self.place, self.scale_percent, self.accent, self.rail);
        let painted = target.begin().and_then(|mut p| {
            p.clear([0, 0, 0, 0]);
            paint_border(&mut p, place.ring, scale, accent);
            if let (Some(track), Some(rail)) = (place.track, rail) {
                paint_scroll_rail(&mut p, track, scale, accent, &rail);
            }
            p.finish()
        });
        painted.and_then(|()| target.present())
    }

    /// What the rail shows from now on; painted at the next frame.
    pub(crate) fn set_rail(&mut self, rail: ScrollRail) {
        if self.rail != Some(rail) {
            self.rail = Some(rail);
            self.stale = self.place.track.is_some();
        }
    }

    /// Starts its fade out; it hides itself at the end.
    pub(crate) fn leave(&mut self) {
        if self.shown {
            self.shown = false;
            self.from = self.opacity;
            self.since = Instant::now();
        }
    }

    /// False once it has faded out.
    pub(crate) fn is_open(&self) -> bool {
        !self.gone
    }

    /// The compositor's clock while it fades.
    pub(crate) fn frame_waits(&self) -> Option<transient::FrameWaits> {
        let moving = !self.gone && (self.stale || !self.shown || self.opacity < 1.0);
        moving.then(transient::request_frame)
    }

    /// One frame of its fade.
    pub(crate) fn on_frame(&mut self, signalled: Option<HANDLE>) {
        if self.gone || !transient::is_frame(signalled) {
            return;
        }
        if self.stale
            && let Err(e) = self.paint()
        {
            tracing::warn!("scroll border: cannot paint: {e}");
        }
        let ms = self.since.elapsed().as_millis() as u64;
        let (opacity, done) = fade(self.shown, self.from, ms, self.animate);
        if opacity != self.opacity {
            self.opacity = opacity;
            transient::set_opacity(self.hwnd, opacity);
        }
        if done && !self.shown {
            self.gone = true;
            on_top::hidden(self.hwnd);
            // SAFETY: our window, on this thread.
            let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
        }
    }
}

impl Drop for ScrollBorder {
    fn drop(&mut self) {
        on_top::hidden(self.hwnd);
        // The swap chain first, while the window still exists.
        self.target = None;
        // SAFETY: our window, on the thread that made it (the border is neither Send nor
        // Sync: it holds an HWND and a swap chain).
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}

/// Makes the hidden window: a plain popup with no frame and no material, topmost, never
/// activated, composed with premultiplied alpha, click-through and left out of captures.
fn create(rect: Rect) -> Result<HWND, WinError> {
    // SAFETY: no module name: the handle of this program, which is never freed.
    let module = unsafe { GetModuleHandleW(None) }
        .map_err(|e| WinError::new("scroll border: GetModuleHandleW", e.code().0))?;
    let instance = HINSTANCE::from(module);
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(wndproc),
        hInstance: instance,
        lpszClassName: CLASS,
        ..Default::default()
    };
    // SAFETY: `wc` is complete and its strings are static.
    if unsafe { RegisterClassExW(&wc) } == 0 {
        let e = windows::core::Error::from_thread();
        if e.code() != ERROR_CLASS_ALREADY_EXISTS.to_hresult() {
            return Err(WinError::new("scroll border: RegisterClassExW", e.code().0));
        }
    }
    // SAFETY: the class is registered; its name and the window's are static.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW
                | WS_EX_TOPMOST
                | WS_EX_NOACTIVATE
                | WS_EX_NOREDIRECTIONBITMAP
                | WS_EX_LAYERED
                | WS_EX_TRANSPARENT,
            CLASS,
            NAME,
            WS_POPUP,
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
            None,
            None,
            Some(instance),
            None,
        )
    }
    .map_err(|e| WinError::new("scroll border: CreateWindowExW", e.code().0))?;
    // A layered window shows nothing until its opacity is set.
    transient::set_opacity(hwnd, 0.0);
    // Never in a capture, above all never in the frames of the run itself.
    let _ = snip_win::leave_out_of_captures(hwnd);
    Ok(hwnd)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if let Some(r) = transient::frame_message(hwnd, msg) {
        return r;
    }
    // SAFETY: the default handling of our own window's message.
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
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

    /// Two DIPs outside the part, one more pixel of window for the hairline; where the part
    /// reaches the monitor's edge the border stays inside it.
    #[test]
    fn the_border_sits_just_outside_the_part_and_inside_the_monitor() {
        let monitor = rect(0, 0, 1920, 1080);
        // The rail (4 px) six pixels right of the border, with 7 px of window past it.
        let at = place(rect(400, 300, 1400, 900), monitor, 100);
        assert_eq!(at.window, rect(397, 297, 1419, 903));
        assert_eq!(at.ring, rect(1, 1, 1005, 605));
        assert_eq!(at.track, Some(rect(1011, 1, 1015, 605)));
        // A part against the monitor's right edge: the rail goes to its left.
        let at = place(rect(900, 300, 1920, 900), monitor, 100);
        assert_eq!(at.window, rect(881, 297, 1920, 903));
        assert_eq!(at.ring, rect(17, 1, 1038, 605));
        assert_eq!(at.track, Some(rect(7, 1, 11, 605)));
        // As wide as the monitor: no room for a rail, and the border stays inside.
        let at = place(rect(0, 100, 1920, 1080), monitor, 150);
        assert_eq!(at.window, rect(0, 96, 1920, 1080));
        assert_eq!(at.ring, rect(1, 1, 1919, 983));
        assert_eq!(at.track, None);
    }

    #[test]
    fn the_border_fades_evenly_in_and_out_and_at_once_without_animations() {
        assert_eq!(fade(true, 0.0, 0, true), (0.0, false));
        let (half, done) = fade(true, 0.0, BORDER_FADE_MS / 2, true);
        assert!((half - 0.5).abs() < 0.01 && !done);
        assert_eq!(fade(true, 0.0, BORDER_FADE_MS, true), (1.0, true));
        // Leaving from where it was.
        let (leaving, _) = fade(false, 0.6, BORDER_FADE_MS / 2, true);
        assert!((leaving - 0.3).abs() < 0.01);
        assert_eq!(fade(false, 1.0, BORDER_FADE_MS * 3, true), (0.0, true));
        assert_eq!(fade(true, 0.0, 0, false), (1.0, true));
    }
}
