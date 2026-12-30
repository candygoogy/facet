//! A see-through window over the desktop that shows only what is painted in it: the
//! countdown's disc, the zone's border and the record bar's tooltip. Each paints its own
//! shadow where it has one, so the window has no frame, no Windows material and no DWM
//! shadow (a plain `WS_POPUP`, unlike the kit's transient windows); like them it is
//! topmost, never activated, composed through DirectComposition with premultiplied alpha
//! (`WS_EX_NOREDIRECTIONBITMAP`), faded through its layered opacity, and excluded from
//! every capture (`WDA_EXCLUDEFROMCAPTURE`), so it is never in the video. The pointer goes
//! through it (`WS_EX_TRANSPARENT`).

use std::cell::Cell;
use std::time::Instant;

use snip_geometry::{Rect, Size};
use snip_render::window::transient;
use snip_render::{Painter, Renderer, Target};
use snip_win::{WinError, on_top};
use windows::Win32::Foundation::{
    ERROR_CLASS_ALREADY_EXISTS, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, HWND_TOPMOST, IsWindowVisible,
    RegisterClassExW, SPI_SETCLIENTAREAANIMATION, SW_HIDE, SWP_NOACTIVATE, SWP_NOCOPYBITS,
    SetWindowPos, ShowWindow, WM_SETTINGCHANGE, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{Interface, PCWSTR, w};

thread_local! {
    /// Windows' theme or accent changed since [`take_theme_change`] last asked.
    static THEME_CHANGED: Cell<bool> = const { Cell::new(false) };
    /// The contrast theme's generation the layers last heard ([`snip_render::contrast::heard`]).
    static CONTRAST_SEEN: Cell<u32> = Cell::new(snip_render::contrast::generation());
}

/// Notes a theme change a window procedure of this thread heard (`WM_SETTINGCHANGE` naming
/// "ImmersiveColorSet", [`snip_win::is_theme_change`]): the layers' and the record bar's
/// windows. "Animation effects" turned on or off counts too (Windows sends the
/// `SystemParametersInfo` action that changed it as `wparam`). The loop then repaints them
/// in the new theme and reads the setting again ([`take_theme_change`]).
pub fn note_theme_change(msg: u32, wparam: usize, lparam: isize) {
    // A contrast theme turned on, off or changed counts as a theme change too.
    let contrast = CONTRAST_SEEN.with(|seen| {
        let mut g = seen.get();
        let heard = snip_render::contrast::heard(msg, &mut g);
        seen.set(g);
        heard
    });
    let animations = msg == WM_SETTINGCHANGE && wparam == SPI_SETCLIENTAREAANIMATION.0 as usize;
    if contrast || animations || snip_win::is_theme_change(msg, lparam) {
        THEME_CHANGED.with(|c| c.set(true));
    }
}

/// Whether the theme or the accent changed since this last asked.
pub fn take_theme_change() -> bool {
    THEME_CHANGED.with(|c| c.replace(false))
}

/// The window class of every layer.
const CLASS: PCWSTR = w!("FacetVideoLayer");

/// Maximum consecutive vblanks a visible paced surface defers when its swap chain's
/// waitable object has not signalled yet, preventing any occlusion/discard deadlock.
pub(crate) const MAX_FRAME_DEFERS: u8 = 2;

/// A see-through, click-through window with its swap chain. Dropping it destroys it.
pub struct Layer {
    hwnd: HWND,
    target: Option<Target>,
    rect: Rect,
    /// The device the swap chain was made on: after a graphics reset it is useless.
    device: usize,
    shown: bool,
    alpha: u8,
    deferred: u8,
    /// Shows the window ([`transient::show`]; a test replaces it so nothing shows).
    pub(crate) show_window: fn(HWND),
    /// How many times it has painted, for tests.
    #[cfg(test)]
    pub(crate) paints: u32,
    /// Skips vblank waits during synthetic-clock tests (`Target::present_immediate`).
    #[cfg(test)]
    pub(crate) present_immediate: bool,
}

impl Layer {
    /// A hidden layer at `rect`, named `name` (for Narrator and the tests' window search).
    pub fn new(renderer: &Renderer, name: PCWSTR, rect: Rect) -> Result<Layer, WinError> {
        let hwnd = create(name, rect)?;
        let target = match renderer.for_paced_window(hwnd.0 as isize, true) {
            Ok(t) => t,
            Err(e) => {
                // SAFETY: our window, made above on this thread, never shown.
                let _ = unsafe { DestroyWindow(hwnd) };
                return Err(e);
            }
        };
        Ok(Layer {
            hwnd,
            target: Some(target),
            rect,
            device: renderer.device().as_raw() as usize,
            shown: false,
            alpha: 0,
            deferred: 0,
            show_window: transient::show,
            #[cfg(test)]
            paints: 0,
            #[cfg(test)]
            present_immediate: false,
        })
    }

    /// Whether the layer still works with `renderer` (no graphics reset since it was made).
    pub fn usable_with(&self, renderer: &Renderer) -> bool {
        self.target.is_some() && self.device == renderer.device().as_raw() as usize
    }

    /// The window.
    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// Where it is, physical pixels on the virtual desktop.
    pub fn rect(&self) -> Rect {
        self.rect
    }

    /// Moves it to `rect`; the swap chain grows when the window does. Paint it again after
    /// a change of size.
    pub fn place(&mut self, rect: Rect) -> Result<(), WinError> {
        if rect == self.rect {
            return Ok(());
        }
        let same_size = rect.size() == self.rect.size();
        self.rect = rect;
        if same_size {
            transient::move_to(self.hwnd, rect.left, rect.top);
            return Ok(());
        }
        // SAFETY: our window, on this thread; plain values.
        let _ = unsafe {
            SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                SWP_NOACTIVATE | SWP_NOCOPYBITS,
            )
        };
        let wanted = Size {
            w: u32::try_from(rect.right - rect.left).unwrap_or(1),
            h: u32::try_from(rect.bottom - rect.top).unwrap_or(1),
        };
        match self.target.as_mut() {
            Some(t) => t.resize(transient::buffer_size(t.size(), wanted)),
            None => Ok(()),
        }
    }

    /// Paints it anew: cleared, then `f` in window coordinates (0, 0 at its top-left).
    pub fn paint(&mut self, f: impl FnOnce(&mut Painter<'_>)) -> Result<(), WinError> {
        let Some(target) = self.target.as_mut() else {
            return Ok(());
        };
        let _ = target.frame_ready();
        self.deferred = 0;
        #[cfg(test)]
        {
            self.paints += 1;
        }
        let painted = target.begin().and_then(|mut p| {
            p.clear([0, 0, 0, 0]);
            f(&mut p);
            p.finish()
        });
        #[cfg(test)]
        let presented = painted.and_then(|()| {
            if self.present_immediate {
                target.present_immediate()
            } else {
                target.present()
            }
        });
        #[cfg(not(test))]
        let presented = painted.and_then(|()| target.present());
        if presented.is_err() {
            // Useless from now on: the owner makes a new one.
            self.target = None;
        }
        presented
    }

    /// Paints and presents only if the visible swap chain's waitable object is ready (or
    /// after [`MAX_FRAME_DEFERS`] consecutive defers), avoiding blocking `Present(1, 0)`
    /// stalls on multi-window vblank ticks. Returns `Ok(false)` when deferred to next tick.
    pub fn paint_if_ready(&mut self, f: impl FnOnce(&mut Painter<'_>)) -> Result<bool, WinError> {
        let Some(target) = self.target.as_mut() else {
            return Ok(true);
        };
        let ready = target.frame_ready();
        // SAFETY: plain query on our own window handle.
        let visible = self.shown && unsafe { IsWindowVisible(self.hwnd) }.as_bool();
        if visible && !ready && self.deferred < MAX_FRAME_DEFERS {
            self.deferred += 1;
            return Ok(false);
        }
        self.deferred = 0;
        #[cfg(test)]
        {
            self.paints += 1;
        }
        let painted = target.begin().and_then(|mut p| {
            p.clear([0, 0, 0, 0]);
            f(&mut p);
            p.finish()
        });
        #[cfg(test)]
        let immediate = (visible && ready) || self.present_immediate;
        #[cfg(not(test))]
        let immediate = visible && ready;
        let presented = painted.and_then(|()| {
            if immediate {
                target.present_immediate()
            } else {
                target.present()
            }
        });
        if presented.is_err() {
            self.target = None;
        }
        presented.map(|()| true)
    }

    /// Takes the opacity of what it shows to `to` from `now` on the compositor, over `ms`
    /// on decelerate from where it is (at once with `ms` 0), under the window's own
    /// ([`Layer::set_opacity`]): no paint and no present ([`Target::fade_content`]).
    pub fn fade_content(&mut self, to: f32, ms: u64, now: Instant) -> Result<(), WinError> {
        match self.target.as_mut() {
            Some(t) => t.fade_content(to, ms, now).map(|_| ()),
            None => Ok(()),
        }
    }

    /// The opacity [`Layer::fade_content`] gives what it shows at `now`: 1 until it is set.
    pub fn content_opacity(&self, now: Instant) -> f32 {
        self.target
            .as_ref()
            .and_then(|t| t.content_opacity(now))
            .unwrap_or(1.0)
    }

    /// Sets the whole window's opacity, 0 to 1.
    pub fn set_opacity(&mut self, opacity: f32) {
        let a = transient::alpha(opacity);
        if a != self.alpha {
            self.alpha = a;
            transient::set_opacity(self.hwnd, opacity);
        }
    }

    /// Shows it without activating it, kept above other topmost windows while it shows.
    pub fn show(&mut self) {
        if !self.shown {
            self.shown = true;
            (self.show_window)(self.hwnd);
        }
    }

    /// Hides it.
    pub fn hide(&mut self) {
        if self.shown {
            self.shown = false;
            on_top::hidden(self.hwnd);
            // SAFETY: our window, on this thread.
            let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
        }
    }

    /// Whether it shows.
    pub fn shown(&self) -> bool {
        self.shown
    }

    /// Whether its opacity on screen is full.
    pub fn whole(&self) -> bool {
        self.alpha == transient::alpha(1.0)
    }
}

impl Drop for Layer {
    fn drop(&mut self) {
        on_top::hidden(self.hwnd);
        // The swap chain first, while the window still exists.
        self.target = None;
        // SAFETY: our window, on the thread that made it (a `Layer` is neither Send nor
        // Sync: it holds an HWND and a swap chain).
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}

/// Makes the hidden window.
fn create(name: PCWSTR, rect: Rect) -> Result<HWND, WinError> {
    // SAFETY: no module name: the handle of this program, which is never freed.
    let module = unsafe { GetModuleHandleW(None) }
        .map_err(|e| WinError::new("layer: GetModuleHandleW", e.code().0))?;
    let instance = HINSTANCE::from(module);
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(layer_proc),
        hInstance: instance,
        lpszClassName: CLASS,
        ..Default::default()
    };
    // SAFETY: `wc` is complete and its strings are static.
    if unsafe { RegisterClassExW(&wc) } == 0 {
        let e = windows::core::Error::from_thread();
        if e.code() != ERROR_CLASS_ALREADY_EXISTS.to_hresult() {
            return Err(WinError::new("layer: RegisterClassExW", e.code().0));
        }
    }
    // SAFETY: the class is registered; its name is static, the window's name lives through
    // the call, which copies it.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW
                | WS_EX_TOPMOST
                | WS_EX_NOACTIVATE
                | WS_EX_NOREDIRECTIONBITMAP
                | WS_EX_LAYERED
                | WS_EX_TRANSPARENT,
            CLASS,
            name,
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
    .map_err(|e| WinError::new("layer: CreateWindowExW", e.code().0))?;
    // A layered window shows nothing until its opacity is set.
    transient::set_opacity(hwnd, 0.0);
    // Never in a capture, above all never in the recording itself (unless the demo switch
    // keeps it capturable, `snip_win::demo_show_chrome`). Best effort: before Windows 10
    // 2004 the call fails (Facet needs Windows 11).
    let _ = snip_win::leave_out_of_captures(hwnd);
    Ok(hwnd)
}

/// The layers' window procedure: the kit's handling (never activated), else the default;
/// a theme change is noted for the loop.
unsafe extern "system" fn layer_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if let Some(r) = transient::frame_message(hwnd, msg) {
        return r;
    }
    snip_win::invalidate_monitors_if_changed(msg, wp.0);
    note_theme_change(msg, wp.0, lp.0);
    // SAFETY: the default handling of our own window's message.
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// A fade of a whole layer: in and out evenly over [`FADE_MS`] (the
/// border fades in with the "3" and out after Stop over 167 ms; the way out is even as
/// every fade out); at once with "Animation effects" off.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fade {
    shown: bool,
    /// When it last turned, and its opacity then.
    since: Option<(std::time::Instant, f32)>,
    animate: bool,
}

/// How long a layer's fade takes, in milliseconds: the renderer's [`snip_render::CLOSE`].
pub const FADE_MS: f32 = snip_render::CLOSE.as_millis() as f32;

impl Fade {
    /// Not shown.
    pub fn new(animate: bool) -> Fade {
        Fade {
            shown: false,
            since: None,
            animate,
        }
    }

    /// Shown, settled: it fades only once turned out.
    pub fn shown_at_once(animate: bool) -> Fade {
        Fade {
            shown: true,
            since: None,
            animate,
        }
    }

    /// Windows' "Animation effects" turned `on` or off: turned off, it is where it goes at
    /// once; turned on, nothing replays.
    pub fn set_enabled(&mut self, on: bool) {
        self.animate = on;
        if !on {
            self.since = None;
        }
    }

    /// Turns it in (`true`) or out at `now`, from where it is.
    pub fn set(&mut self, shown: bool, now: std::time::Instant) {
        if shown == self.shown {
            return;
        }
        let from = self.opacity(now);
        self.shown = shown;
        self.since = self.animate.then_some((now, from));
    }

    /// Whether it is (going) in.
    pub fn shown(&self) -> bool {
        self.shown
    }

    /// The opacity at `now`.
    pub fn opacity(&self, now: std::time::Instant) -> f32 {
        let end = if self.shown { 1.0 } else { 0.0 };
        let Some((start, from)) = self.since else {
            return end;
        };
        let t = (now.saturating_duration_since(start).as_secs_f32() * 1000.0 / FADE_MS).min(1.0);
        from + (end - from) * t
    }

    /// Whether it still moves at `now`.
    pub fn moving(&self, now: std::time::Instant) -> bool {
        self.since.is_some_and(|(start, _)| {
            now.saturating_duration_since(start).as_secs_f32() * 1000.0 < FADE_MS
        })
    }

    /// Whether it is out and done fading.
    pub fn gone(&self, now: std::time::Instant) -> bool {
        !self.shown && !self.moving(now)
    }
}

/// One part of what a window shows that comes and goes: its own fade, or one it is
/// multiplied by (the border's and the record bar's "away while minimised").
pub trait Fading {
    /// Whether it is (going) in.
    fn wanted(&self) -> bool;
    /// Whether it still moves at `now`.
    fn moving(&self, now: std::time::Instant) -> bool;
}

impl Fading for Fade {
    fn wanted(&self) -> bool {
        self.shown
    }
    fn moving(&self, now: std::time::Instant) -> bool {
        Fade::moving(self, now)
    }
}

impl Fading for snip_render::Presence {
    fn wanted(&self) -> bool {
        self.shown()
    }
    fn moving(&self, now: std::time::Instant) -> bool {
        self.running(now)
    }
}

/// Whether a window that fades needs a frame at `now` for its `parts`: while one moves, and
/// once more while it is still on screen (`on_screen`) though one is out, the frame that
/// hides it, or not there whole yet (`whole`: what the last frame left on screen is at rest)
/// though all are in, the frame that lands it. The rule of every window here that fades: the
/// fade's frames stop once it ends, so the last one may fall short of it, and with
/// "Animation effects" off there is none at all; without that frame the window would stay
/// on screen, or a little see-through.
pub fn fade_due(
    on_screen: bool,
    whole: bool,
    parts: &[&dyn Fading],
    now: std::time::Instant,
) -> bool {
    parts.iter().any(|p| p.moving(now))
        || on_screen && (!whole || parts.iter().any(|p| !p.wanted()))
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    /// A theme switch while recording reaches the loop through the
    /// layers' window procedure, once. A hidden layer window, never shown.
    #[test]
    fn a_theme_change_heard_by_a_layer_is_taken_once() {
        use windows::Win32::UI::WindowsAndMessaging::SendMessageW;
        let rect = Rect {
            left: 0,
            top: 0,
            right: 8,
            bottom: 8,
        };
        let hwnd = create(w!("Facet test layer"), rect).unwrap();
        let area = |a: &str| a.encode_utf16().chain([0]).collect::<Vec<u16>>();
        let send = |a: Option<&[u16]>| {
            let lp = a.map_or(0, |a| a.as_ptr() as isize);
            // SAFETY: this thread's window; `lp` is 0 or a live NUL-terminated string.
            unsafe { SendMessageW(hwnd, WM_SETTINGCHANGE, Some(WPARAM(0)), Some(LPARAM(lp))) };
        };
        let _ = take_theme_change();
        send(Some(&area("WindowMetrics")));
        send(None);
        assert!(!take_theme_change());
        send(Some(&area("ImmersiveColorSet")));
        assert!(take_theme_change());
        assert!(!take_theme_change(), "taken once");
        // "Animation effects" turned on or off is heard too, once; another setting is not.
        let set = |action: u32| {
            // SAFETY: this thread's window, with no string.
            unsafe {
                SendMessageW(
                    hwnd,
                    WM_SETTINGCHANGE,
                    Some(WPARAM(action as usize)),
                    Some(LPARAM(0)),
                )
            };
        };
        set(SPI_SETCLIENTAREAANIMATION.0);
        assert!(take_theme_change(), "Animation effects");
        assert!(!take_theme_change(), "taken once");
        set(windows::Win32::UI::WindowsAndMessaging::SPI_SETWORKAREA.0);
        assert!(!take_theme_change(), "the work area");
        // SAFETY: made on this thread above and not used afterwards.
        let _ = unsafe { DestroyWindow(hwnd) };
    }

    /// A window turned out at `t0` gets a frame until one has hidden it, whatever the time
    /// of the frames, with animations on and off; a settled one, shown or hidden, none.
    #[test]
    fn a_window_turned_out_gets_its_hiding_frame() {
        let t0 = Instant::now();
        let after = t0 + Duration::from_millis(400);
        for animate in [true, false] {
            let mut fade = Fade::shown_at_once(animate);
            let mut away = snip_render::Presence::shown_at_once(snip_render::BAR, animate);
            assert!(!fade_due(true, true, &[&fade, &away], after));
            away.set(false, t0);
            // On screen once its fade ended between two frames (or never ran): one more.
            assert!(
                fade_due(true, true, &[&fade, &away], after),
                "animate {animate}"
            );
            // That frame hid it: no more.
            assert!(!fade_due(false, true, &[&fade, &away], after));
            away.set(true, t0);
            fade.set(false, t0);
            assert!(
                fade_due(true, true, &[&fade, &away], after),
                "animate {animate}"
            );
            assert!(!fade_due(false, true, &[&fade, &away], after));
        }
    }

    #[test]
    fn a_fade_goes_in_and_out_evenly_from_where_it_got_to() {
        let t0 = Instant::now();
        let mut f = Fade::new(true);
        assert_eq!(f.opacity(t0), 0.0);
        f.set(true, t0);
        let half = f.opacity(t0 + Duration::from_micros(83_500));
        assert!((half - 0.5).abs() < 0.01, "{half}");
        assert_eq!(f.opacity(t0 + Duration::from_millis(200)), 1.0);
        let t1 = t0 + Duration::from_millis(500);
        f.set(false, t1);
        // Evenly: half gone at half the time.
        let out = f.opacity(t1 + Duration::from_micros(83_500));
        assert!((out - 0.5).abs() < 0.01, "{out}");
        assert!(f.gone(t1 + Duration::from_millis(170)));
        // Turned back halfway out: in again from there.
        let t2 = t1 + Duration::from_millis(500);
        f.set(true, t2);
        let t3 = t2 + Duration::from_millis(500);
        f.set(false, t3);
        let mid = t3 + Duration::from_micros(83_500);
        let reached = f.opacity(mid);
        f.set(true, mid);
        assert!((reached - 0.5).abs() < 0.01, "{reached}");
        assert_eq!(f.opacity(mid), reached);
        let mut off = Fade::new(false);
        off.set(true, t0);
        assert_eq!(off.opacity(t0), 1.0);
        assert!(!off.moving(t0));
    }
}
