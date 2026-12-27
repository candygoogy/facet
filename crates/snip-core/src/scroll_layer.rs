//! A see-through window over the desktop that shows only what is painted in it: the border
//! and rail of a scrolling capture, and its bar's tooltip. A plain popup with no frame, no
//! Windows material and no shadow of its own; topmost, never activated, composed with
//! premultiplied alpha, faded through its layered opacity, click-through, and left out of
//! every capture. As the recording helper's layer is (`snip-video`'s `layer.rs`), for Core.

use snip_geometry::{Rect, Size};
use snip_render::window::transient;
use snip_render::{Painter, Renderer, Target};
use snip_win::{WinError, on_top};
use windows::Win32::Foundation::{
    ERROR_CLASS_ALREADY_EXISTS, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, HWND_TOPMOST, RegisterClassExW, SW_HIDE,
    SWP_NOACTIVATE, SWP_NOCOPYBITS, SetWindowPos, ShowWindow, WNDCLASSEXW, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{Interface, PCWSTR, w};

const CLASS: PCWSTR = w!("snip.scrolllayer");

/// One such window. Dropping it closes the window.
pub(crate) struct Layer {
    hwnd: HWND,
    /// Released before the window goes.
    target: Option<Target>,
    rect: Rect,
    /// The device the swap chain was made on: after a graphics reset it is useless.
    device: usize,
    shown: bool,
    alpha: u8,
}

impl Layer {
    /// A hidden layer at `rect` (physical pixels on the virtual desktop), named `name` for
    /// Narrator and for tests that look for it.
    pub(crate) fn new(renderer: &Renderer, name: PCWSTR, rect: Rect) -> Result<Layer, WinError> {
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
        })
    }

    /// Whether the layer still works with `renderer` (no graphics reset since it was made,
    /// and no failed paint).
    pub(crate) fn usable_with(&self, renderer: &Renderer) -> bool {
        self.target.is_some() && self.device == renderer.device().as_raw() as usize
    }

    /// Moves it to `rect`; the swap chain grows when the window does. Paint it again after
    /// a change of size.
    pub(crate) fn place(&mut self, rect: Rect) -> Result<(), WinError> {
        if rect == self.rect {
            return Ok(());
        }
        self.rect = rect;
        // SAFETY: our window, on this thread.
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
            w: rect.width().max(1),
            h: rect.height().max(1),
        };
        match self.target.as_mut() {
            Some(t) => t.resize(transient::buffer_size(t.size(), wanted)),
            None => Ok(()),
        }
    }

    /// Paints it anew: cleared, then `f` in the window's own coordinates.
    pub(crate) fn paint(&mut self, f: impl FnOnce(&mut Painter<'_>)) -> Result<(), WinError> {
        let Some(target) = self.target.as_mut() else {
            return Ok(());
        };
        let _ = target.frame_ready();
        let painted = target.begin().and_then(|mut p| {
            p.clear([0, 0, 0, 0]);
            f(&mut p);
            p.finish()
        });
        let presented = painted.and_then(|()| target.present());
        if presented.is_err() {
            // Useless from now on: its owner makes a new one or goes without.
            self.target = None;
        }
        presented
    }

    /// Its opacity as a whole, 0.0 to 1.0.
    pub(crate) fn set_opacity(&mut self, opacity: f32) {
        let alpha = transient::alpha(opacity);
        if alpha != self.alpha {
            self.alpha = alpha;
            transient::set_opacity(self.hwnd, opacity);
        }
    }

    /// Shows it without activating it, kept above other topmost windows while it shows.
    pub(crate) fn show(&mut self) {
        if !self.shown {
            self.shown = true;
            transient::show(self.hwnd);
        }
    }

    /// Hides it.
    pub(crate) fn hide(&mut self) {
        if self.shown {
            self.shown = false;
            on_top::hidden(self.hwnd);
            // SAFETY: our window, on this thread.
            let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
        }
    }

    /// Whether it shows.
    pub(crate) fn shown(&self) -> bool {
        self.shown
    }
}

impl Drop for Layer {
    fn drop(&mut self) {
        on_top::hidden(self.hwnd);
        // The swap chain first, while the window still exists.
        self.target = None;
        // SAFETY: our window, on the thread that made it (a layer is neither Send nor
        // Sync: it holds an HWND and a swap chain).
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}

/// Makes the hidden window.
fn create(name: PCWSTR, rect: Rect) -> Result<HWND, WinError> {
    // SAFETY: no module name: the handle of this program, which is never freed.
    let module = unsafe { GetModuleHandleW(None) }
        .map_err(|e| WinError::new("scroll layer: GetModuleHandleW", e.code().0))?;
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
            return Err(WinError::new("scroll layer: RegisterClassExW", e.code().0));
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
    .map_err(|e| WinError::new("scroll layer: CreateWindowExW", e.code().0))?;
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
