//! The optional notification-area icon a left click starts a capture,
//! a right click asks Core for snip's own menu ([`TrayCommand::Menu`]), which Core shows
//! by the icon. Core makes it while `general.tray_icon` is on.
//!
//! It shows snip's app icon, the program's icon resource 1 (Windows' stock application icon
//! in a program without it, such as a test), paler while the shortcuts are paused
//! ([`pale_icon_pixels`], as the tray menu's header shows it). It lives on a hidden window of
//! this thread, so the thread must run a message loop (Core's does).

use std::cell::Cell;
use std::rc::Rc;

use snip_geometry::{Bitmap, Point, Rect, Size};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateDIBSection, DIB_RGB_COLORS, DeleteObject,
    GetDC, GetDIBits, GetObjectW, HBITMAP, ReleaseDC,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Controls::{_LI_METRIC, LIM_SMALL};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION,
    NIN_SELECT, NOTIFY_ICON_DATA_FLAGS, NOTIFY_ICON_MESSAGE, NOTIFYICON_VERSION_4, NOTIFYICONDATAW,
    NOTIFYICONIDENTIFIER, Shell_NotifyIconGetRect, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, DefWindowProcW, DestroyIcon, DestroyWindow, GWLP_USERDATA, GetIconInfo,
    GetWindowLongPtrW, HICON, ICONINFO, IDI_APPLICATION, IMAGE_ICON, KillTimer, LR_DEFAULTCOLOR,
    LoadIconW, LoadImageW, PostMessageW, RegisterWindowMessageW, SetForegroundWindow, SetTimer,
    SetWindowLongPtrW, WM_APP, WM_CONTEXTMENU, WM_LBUTTONUP, WM_NULL, WM_TIMER,
};
use windows::core::{HRESULT, PCWSTR, s, w};

use crate::WinError;
use crate::system::{create_window, wide};

/// What the icon or its menu asks Core to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    /// A new screenshot, as the shortcut makes one (a left click too).
    New,
    /// A new recording (the menu has it only when recording is available).
    Record,
    /// The Text extractor (the menu has it only with text recognition on).
    TextExtractor,
    /// Pause the shortcuts, or resume them.
    PauseToggle,
    /// Open the Home window (the menu's "Open Facet").
    Home,
    /// Open the settings window.
    Settings,
    /// End Core, as `snip quit` does.
    Quit,
    /// Show the menu: a right click (or the context-menu key) on the icon, at `at`, with
    /// the icon's own rect when the shell gives it. This thread has just been given the
    /// foreground, as Windows asks before a notification-area menu shows.
    Menu {
        /// Where the click was, in physical pixels on the virtual desktop.
        at: Point,
        /// The icon's rect, physical pixels.
        icon: Option<Rect>,
    },
}

fn tooltip(paused: bool) -> &'static str {
    if paused {
        "Facet (shortcuts paused)"
    } else {
        "Facet"
    }
}

/// The icon's id among this window's icons.
const ICON_ID: u32 = 1;
/// The message the shell sends the window for the icon (version 4: the event is the low
/// word of `lParam`, the click's position in `wParam`).
const WM_TRAY: u32 = WM_APP + 1;
const RETRY_TIMER: usize = 1;
const RETRY_MS: [u32; 4] = [500, 1000, 2000, 4000];
const CLASS: &str = "snip-tray";
/// Enter or Space on the focused icon: the shell's `NIN_KEYSELECT`, which the crate lacks.
const NIN_KEYSELECT: u32 = NIN_SELECT | 1;

struct Shared {
    on: Box<dyn Fn(TrayCommand)>,
    paused: Cell<bool>,
    /// The `TaskbarCreated` message: Explorer started again and the icon must be added again.
    taskbar_created: u32,
    retry: Cell<usize>,
    /// The icon as it shows while the shortcuts work, and paler while they are paused.
    icons: Icons,
}

/// The tray's two icons.
struct Icons {
    /// snip's own icon, or Windows' stock application icon where it is missing.
    normal: HICON,
    /// `normal` is snip's own, destroyed with the tray (the stock icon is shared).
    own: bool,
    /// The paler copy of `normal` ([`pale_icon_pixels`]), destroyed with the tray; `None`
    /// when it could not be made, and `normal` shows while paused too.
    paused: Option<HICON>,
}

impl Icons {
    fn load() -> Result<Icons, WinError> {
        let (normal, own) = match own_icon() {
            Some(icon) => (icon, true),
            None => {
                // SAFETY: a stock icon of the system, shared and never freed.
                let stock = unsafe { LoadIconW(None, IDI_APPLICATION) }
                    .map_err(|e| WinError::from_win("LoadIconW", &e))?;
                (stock, false)
            }
        };
        Ok(Icons {
            normal,
            own,
            paused: paused_icon(normal),
        })
    }

    fn get(&self, paused: bool) -> HICON {
        match self.paused {
            Some(icon) if paused => icon,
            _ => self.normal,
        }
    }
}

impl Drop for Icons {
    fn drop(&mut self) {
        // SAFETY: ours (from `LoadIconMetric` and `CreateIconIndirect`); the shell no longer
        // shows them.
        unsafe {
            if self.own {
                let _ = DestroyIcon(self.normal);
            }
            if let Some(icon) = self.paused {
                let _ = DestroyIcon(icon);
            }
        }
    }
}

/// The notification-area icon. Dropping it removes the icon.
pub struct Tray {
    hwnd: HWND,
    shared: Rc<Shared>,
}

impl Tray {
    /// Adds the icon as soon as the taskbar is ready. `on` runs on this thread, from
    /// its message loop, for each click; it should only hand the command on.
    pub fn show(paused: bool, on: impl Fn(TrayCommand) + 'static) -> Result<Tray, WinError> {
        let icons = Icons::load()?;
        let class = wide(CLASS);
        // A hidden top-level window: message-only ones get no `TaskbarCreated` broadcast.
        // SAFETY: The tray class always uses this static procedure, which accepts unset window data.
        let hwnd = unsafe { create_window(&class, Some(tray_proc), false) }?;
        // SAFETY: plain registration of a message name; the string is a literal.
        let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
        let shared = Rc::new(Shared {
            on: Box::new(on),
            paused: Cell::new(paused),
            taskbar_created,
            retry: Cell::new(0),
            icons,
        });
        // SAFETY: our own window, on this thread. The pointer stays valid until `Drop`,
        // which clears it before the `Rc` goes.
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, Rc::as_ptr(&shared) as isize) };
        let tray = Tray { hwnd, shared };
        // Explorer can start after us. Keep the window that hears TaskbarCreated.
        install_icon(hwnd, &tray.shared, 0);
        Ok(tray)
    }

    /// Shows whether the shortcuts are paused, in the tooltip and the icon (paler while
    /// paused). Tray icons change at once.
    pub fn set_paused(&mut self, paused: bool) {
        if self.shared.paused.replace(paused) == paused {
            return;
        }
        let mut data = icon_data(self.hwnd, paused, NIF_ICON | NIF_TIP | NIF_SHOWTIP);
        data.hIcon = self.shared.icons.get(paused);
        if self.shared.retry.get() != 0 || !notify(NIM_MODIFY, &data) {
            install_icon(self.hwnd, &self.shared, 0);
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        // SAFETY: our own window, on the thread that made it; no message reaches the
        // window procedure with the pointer after this.
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let data = icon_data(self.hwnd, false, NOTIFY_ICON_DATA_FLAGS(0));
            notify(NIM_DELETE, &data);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

fn icon_data(hwnd: HWND, paused: bool, flags: NOTIFY_ICON_DATA_FLAGS) -> NOTIFYICONDATAW {
    let mut data = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: ICON_ID,
        uFlags: flags,
        uCallbackMessage: WM_TRAY,
        ..Default::default()
    };
    for (slot, unit) in data.szTip.iter_mut().zip(tooltip(paused).encode_utf16()) {
        *slot = unit;
    }
    data
}

type LoadIconMetricFn =
    unsafe extern "system" fn(HINSTANCE, PCWSTR, _LI_METRIC, *mut HICON) -> HRESULT;

/// snip's app icon, this program's icon resource 1, at the small-icon size for the current
/// DPI. `LoadIconMetric` lives only in comctl32's version 6 (`facet.exe`'s manifest asks
/// for it), so it is looked up as `dialog.rs` looks up the task dialog; `None` without it
/// or without the resource. The caller destroys the icon.
fn own_icon() -> Option<HICON> {
    // SAFETY: loading a system library by name; its handle is kept for the process's life
    // (never freed), so the function pointer below stays valid.
    let comctl = unsafe { LoadLibraryW(w!("comctl32.dll")) }.ok()?;
    // SAFETY: a live module handle and a NUL-terminated name.
    let f = unsafe { GetProcAddress(comctl, s!("LoadIconMetric")) }?;
    // SAFETY: comctl32 exports LoadIconMetric with exactly this signature (commctrl.h:
    // `HRESULT LoadIconMetric(HINSTANCE, PCWSTR, int, HICON*)`, stdcall, which is "system").
    let load =
        unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, LoadIconMetricFn>(f) };
    // SAFETY: `None` names this program's own module, which lives as long as the process.
    let exe = unsafe { GetModuleHandleW(None) }.ok()?;
    let mut icon = HICON::default();
    // SAFETY: `exe` is live; the name is MAKEINTRESOURCE(1), an integer id, not a pointer;
    // `icon` is written once the call succeeds.
    unsafe {
        load(
            exe.into(),
            PCWSTR(std::ptr::without_provenance(1)),
            LIM_SMALL,
            &mut icon,
        )
    }
    .ok()
    .ok()?;
    (!icon.is_invalid()).then_some(icon)
}

fn notify(message: NOTIFY_ICON_MESSAGE, data: &NOTIFYICONDATAW) -> bool {
    #[cfg(test)]
    if let Some(ok) = tests::shell(message, data) {
        return ok;
    }
    // SAFETY: `data` is filled in and lives through the call.
    unsafe { Shell_NotifyIconW(message, data) }.as_bool()
}

/// Explorer may still be busy when it announces the taskbar. Try a few times, then
/// sleep until its next announcement or a change to the shortcuts.
fn install_icon(hwnd: HWND, shared: &Shared, attempt: usize) {
    if shared.retry.replace(0) != 0 {
        // SAFETY: this window owns the timer.
        let _ = unsafe { KillTimer(Some(hwnd), RETRY_TIMER) };
    }
    if let Err(e) = add_icon(hwnd, shared.paused.get(), &shared.icons) {
        if let Some(&delay) = RETRY_MS.get(attempt) {
            // SAFETY: our window, on its own thread. Destruction cancels the timer.
            if unsafe { SetTimer(Some(hwnd), RETRY_TIMER, delay, None) } != 0 {
                shared.retry.set(attempt + 1);
                return;
            }
        }
        tracing::warn!("tray: cannot add the icon: {e}");
    }
}

fn add_icon(hwnd: HWND, paused: bool, icons: &Icons) -> Result<(), WinError> {
    let mut data = icon_data(hwnd, paused, NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP);
    data.hIcon = icons.get(paused);
    // TaskbarCreated can also mean a DPI change with the icon still present.
    if !notify(NIM_ADD, &data) && !notify(NIM_MODIFY, &data) {
        return Err(WinError::failed("Shell_NotifyIconW (add)"));
    }
    data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
    if !notify(NIM_SETVERSION, &data) {
        notify(NIM_DELETE, &data);
        return Err(WinError::failed("Shell_NotifyIconW (version)"));
    }
    Ok(())
}

/// The icon's rect on screen, as the shell has it; `None` when it cannot tell (the icon is
/// in the overflow area, which is closed).
fn icon_rect(hwnd: HWND) -> Option<Rect> {
    let id = NOTIFYICONIDENTIFIER {
        cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
        hWnd: hwnd,
        uID: ICON_ID,
        ..Default::default()
    };
    // SAFETY: `id` is a live, complete identifier of our own icon.
    let r = unsafe { Shell_NotifyIconGetRect(&id) }.ok()?;
    (r.right > r.left && r.bottom > r.top).then_some(crate::frame::rect(r))
}

/// A right click on the icon: the foreground for this thread, as Windows asks before a
/// notification-area menu shows (without it the menu cannot take the keyboard, and a click
/// elsewhere does not close it), then the menu is Core's to show.
fn ask_for_menu(hwnd: HWND, shared: &Shared, x: i32, y: i32) {
    // SAFETY: our own window.
    let _ = unsafe { SetForegroundWindow(hwnd) };
    (shared.on)(TrayCommand::Menu {
        at: Point { x, y },
        icon: icon_rect(hwnd),
    });
    // The documented companion of the call above: the shell's next menu works properly.
    // SAFETY: posting to our own window.
    let _ = unsafe { PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0)) };
}

unsafe extern "system" fn tray_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: the pointer is the `Rc<Shared>` of the `Tray` that owns this window, or 0;
    // `Drop` clears it before the data goes, and both run on this thread.
    let shared = unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Shared).as_ref() };
    if let Some(shared) = shared {
        if msg == WM_TRAY {
            let event = (lp.0 & 0xFFFF) as u32;
            // Version 4: the anchor is the click's position, as two signed words.
            let x = i32::from((wp.0 & 0xFFFF) as u16 as i16);
            let y = i32::from(((wp.0 >> 16) & 0xFFFF) as u16 as i16);
            match event {
                WM_LBUTTONUP | NIN_KEYSELECT => (shared.on)(TrayCommand::New),
                WM_CONTEXTMENU => ask_for_menu(hwnd, shared, x, y),
                _ => {}
            }
            return LRESULT(0);
        }
        if shared.taskbar_created != 0 && msg == shared.taskbar_created {
            install_icon(hwnd, shared, 0);
            return LRESULT(0);
        }
        if msg == WM_TIMER && wp.0 == RETRY_TIMER {
            let attempt = shared.retry.get();
            if attempt != 0 {
                install_icon(hwnd, shared, attempt);
            }
            return LRESULT(0);
        }
    }
    // SAFETY: the arguments are the ones Windows passed to this window procedure.
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// snip's app icon (this program's icon resource 1) at `size` pixels square, as
/// premultiplied BGRA for the renderer: the tray menu's header shows it. Windows picks the
/// icon's nearest frame and scales it. `None` without the resource (a test program) or
/// when it cannot be read.
pub fn app_icon_bitmap(size: u32) -> Option<Bitmap> {
    let side = i32::try_from(size).ok().filter(|s| *s > 0)?;
    // SAFETY: `None` names this program's own module, which lives as long as the process.
    let exe = unsafe { GetModuleHandleW(None) }.ok()?;
    // SAFETY: `exe` is live; the name is MAKEINTRESOURCE(1), an integer id, not a pointer.
    let handle = unsafe {
        LoadImageW(
            Some(exe.into()),
            PCWSTR(std::ptr::without_provenance(1)),
            IMAGE_ICON,
            side,
            side,
            LR_DEFAULTCOLOR,
        )
    }
    .ok()?;
    let icon = HICON(handle.0);
    let pixels = icon_pixels(icon, side);
    // SAFETY: ours, from LoadImageW without LR_SHARED.
    let _ = unsafe { DestroyIcon(icon) };
    pixels
}

/// The colour pixels of `icon`, `side` pixels square, premultiplied.
fn icon_pixels(icon: HICON, side: i32) -> Option<Bitmap> {
    let info = IconBitmaps::of(icon)?;
    let mut bgra = info.color_bgra(side, side)?;
    for px in bgra.as_chunks_mut::<4>().0 {
        let a = u16::from(px[3]);
        for c in &mut px[..3] {
            *c = ((u16::from(*c) * a + 127) / 255) as u8;
        }
    }
    Some(Bitmap {
        size: Size {
            w: side as u32,
            h: side as u32,
        },
        bgra,
    })
}

/// How strong the app's icon is while the shortcuts are paused (the tray icon, the tray
/// menu's header).
const PAUSED_ICON_OPACITY: f32 = 0.8;

/// The app's icon as it looks while the shortcuts are paused, made from its pixels `bgra`
/// (32-bit BGRA rows, `premultiplied` or straight alpha): 60 % of the way to grey, then
/// [`PAUSED_ICON_OPACITY`] strong, like CSS `grayscale(.6)` softened.
pub fn pale_icon_pixels(bgra: &mut [u8], premultiplied: bool) {
    // Premultiplied colour fades with the alpha; straight colour keeps its value.
    let colour = if premultiplied {
        PAUSED_ICON_OPACITY
    } else {
        1.0
    };
    for px in bgra.as_chunks_mut::<4>().0 {
        let grey = (u16::from(px[0]) * 29 + u16::from(px[1]) * 150 + u16::from(px[2]) * 77) / 256;
        for c in &mut px[..3] {
            let v = f32::from(*c) * 0.4 + f32::from(grey as u8) * 0.6;
            *c = (v * colour).round() as u8;
        }
        px[3] = (f32::from(px[3]) * PAUSED_ICON_OPACITY).round() as u8;
    }
}

/// A paler copy of `icon` for the paused shortcuts ([`pale_icon_pixels`]), the same size,
/// with the same mask; the caller destroys it. `None` when it cannot be made.
fn paused_icon(icon: HICON) -> Option<HICON> {
    let info = IconBitmaps::of(icon)?;
    let mut bm = BITMAP::default();
    // SAFETY: a live bitmap from GetIconInfo; `bm` is as large as the call is told.
    let got = unsafe {
        GetObjectW(
            info.0.hbmColor.into(),
            size_of::<BITMAP>() as i32,
            Some((&raw mut bm).cast()),
        )
    };
    if got == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 {
        return None;
    }
    let (w, h) = (bm.bmWidth, bm.bmHeight);
    let mut bgra = info.color_bgra(w, h)?;
    pale_icon_pixels(&mut bgra, false);
    let header = bgra_header(w, h);
    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    // SAFETY: `header` describes a 32-bit top-down DIB; `bits` receives its pixels.
    let dib: HBITMAP =
        unsafe { CreateDIBSection(None, &header, DIB_RGB_COLORS, &mut bits, None, 0) }.ok()?;
    if bits.is_null() {
        // SAFETY: the section made just above.
        let _ = unsafe { DeleteObject(dib.into()) };
        return None;
    }
    // SAFETY: the section holds `w * h` 32-bit pixels, as many bytes as `bgra`.
    unsafe { std::ptr::copy_nonoverlapping(bgra.as_ptr(), bits.cast::<u8>(), bgra.len()) };
    let pale = ICONINFO {
        fIcon: true.into(),
        hbmMask: info.0.hbmMask,
        hbmColor: dib,
        ..Default::default()
    };
    // SAFETY: both bitmaps are live; the icon copies them.
    let made = unsafe { CreateIconIndirect(&pale) };
    // SAFETY: the section made above, no longer needed once copied.
    let _ = unsafe { DeleteObject(dib.into()) };
    made.ok().filter(|i| !i.is_invalid())
}

/// The bitmaps of an icon ([`GetIconInfo`]), deleted when dropped.
struct IconBitmaps(ICONINFO);

impl IconBitmaps {
    /// `None` for an icon without colour bitmap (a monochrome one).
    fn of(icon: HICON) -> Option<IconBitmaps> {
        let mut info = ICONINFO::default();
        // SAFETY: a live icon; `info` is written by the call, its bitmaps are ours to delete.
        unsafe { GetIconInfo(icon, &mut info) }.ok()?;
        let info = IconBitmaps(info);
        (!info.0.hbmColor.is_invalid()).then_some(info)
    }

    /// The colour bitmap as `w` by `h` 32-bit BGRA pixels, rows top to bottom, as stored
    /// (straight alpha).
    fn color_bgra(&self, w: i32, h: i32) -> Option<Vec<u8>> {
        let mut header = bgra_header(w, h);
        let mut bgra = vec![0u8; (w as usize) * (h as usize) * 4];
        // SAFETY: a screen DC for the conversion, released below.
        let dc = unsafe { GetDC(None) };
        // SAFETY: `bgra` holds `h` rows of `w * 4` bytes, the format `header` asks for.
        let rows = unsafe {
            GetDIBits(
                dc,
                self.0.hbmColor,
                0,
                h as u32,
                Some(bgra.as_mut_ptr().cast()),
                &mut header,
                DIB_RGB_COLORS,
            )
        };
        // SAFETY: the DC from GetDC above.
        unsafe { ReleaseDC(None, dc) };
        (rows == h).then_some(bgra)
    }
}

impl Drop for IconBitmaps {
    fn drop(&mut self) {
        // SAFETY: the bitmaps came from GetIconInfo; deleting a null one does nothing.
        unsafe {
            let _ = DeleteObject(self.0.hbmColor.into());
            let _ = DeleteObject(self.0.hbmMask.into());
        }
    }
}

/// A 32-bit, top-down `w` by `h` DIB's header.
pub fn bgra_header(w: i32, h: i32) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            // Negative: rows top to bottom.
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Default)]
    struct Shell {
        ready: bool,
        calls: Vec<NOTIFY_ICON_MESSAGE>,
        tip: String,
    }

    thread_local! {
        static SHELL: RefCell<Option<Shell>> = const { RefCell::new(None) };
    }

    pub(super) fn shell(message: NOTIFY_ICON_MESSAGE, data: &NOTIFYICONDATAW) -> Option<bool> {
        SHELL.with_borrow_mut(|s| {
            let s = s.as_mut()?;
            s.calls.push(message);
            if s.ready && (message == NIM_ADD || message == NIM_MODIFY) {
                s.tip = String::from_utf16_lossy(&data.szTip)
                    .trim_end_matches('\0')
                    .into();
            }
            Some(s.ready)
        })
    }

    #[test]
    fn a_late_taskbar_gets_the_current_pause_state() {
        SHELL.set(Some(Shell::default()));
        let mut tray = Tray::show(false, |_| {}).expect("keep listening for TaskbarCreated");
        tray.set_paused(true);
        SHELL.with_borrow_mut(|s| {
            let s = s.as_mut().unwrap();
            s.ready = true;
            s.calls.clear();
        });
        // SAFETY: the tray owns this window on this thread. Only the shell is simulated.
        unsafe { tray_proc(tray.hwnd, tray.shared.taskbar_created, WPARAM(0), LPARAM(0)) };
        drop(tray);
        let s = SHELL.take().unwrap();
        assert_eq!(s.calls, [NIM_ADD, NIM_SETVERSION, NIM_DELETE]);
        assert_eq!(s.tip, tooltip(true));
    }

    #[test]
    fn a_busy_taskbar_is_retried_only_until_success_or_the_limit() {
        SHELL.set(Some(Shell::default()));
        let mut tray = Tray::show(false, |_| {}).unwrap();
        let tick = |tray: &Tray| {
            // SAFETY: simulate a timer message to this test's own window.
            unsafe { tray_proc(tray.hwnd, WM_TIMER, WPARAM(RETRY_TIMER), LPARAM(0)) };
        };
        for i in 1..=RETRY_MS.len() {
            assert_eq!(tray.shared.retry.get(), i);
            tick(&tray);
        }
        assert_eq!(tray.shared.retry.get(), 0);
        tray.set_paused(true);
        assert_eq!(tray.shared.retry.get(), 1);
        SHELL.with_borrow_mut(|s| {
            let s = s.as_mut().unwrap();
            s.ready = true;
            s.calls.clear();
        });
        tick(&tray);
        assert_eq!(tray.shared.retry.get(), 0);
        tick(&tray); // A queued timer after success does nothing.
        drop(tray);
        let s = SHELL.take().unwrap();
        assert_eq!(s.calls, [NIM_ADD, NIM_SETVERSION, NIM_DELETE]);
        assert_eq!(s.tip, tooltip(true));
    }

    /// The paused icon is the same pale pixel in either alpha form: premultiplied colour
    /// fades with its alpha, straight colour keeps its value.
    #[test]
    fn the_paused_icon_greys_and_fades_in_either_alpha_form() {
        let mut straight = [0x00, 0x00, 0xff, 0xff, 0x40, 0x80, 0xc0, 0x80];
        let mut premultiplied = [0x00, 0x00, 0xff, 0xff, 0x20, 0x40, 0x60, 0x80];
        pale_icon_pixels(&mut straight, false);
        pale_icon_pixels(&mut premultiplied, true);
        // Opaque red: 60 % to its grey, 80 % strong.
        assert_eq!(premultiplied[..4], [0x24, 0x24, 0x76, 0xcc]);
        assert_eq!(straight[..4], [0x2e, 0x2e, 0x94, 0xcc]);
        for i in 0..2 {
            let px = |b: &[u8; 8], c: usize| f32::from(b[i * 4 + c]);
            let a = px(&straight, 3) / 255.0;
            assert_eq!(px(&straight, 3), px(&premultiplied, 3));
            for c in 0..3 {
                let unmixed = px(&premultiplied, c) / a;
                assert!((unmixed - px(&straight, c)).abs() <= 2.0, "{i} {c}");
            }
        }
    }

    /// A paused copy of an icon can be made, the size of the original.
    #[test]
    fn a_paused_icon_is_made_from_the_stock_icon() {
        // SAFETY: a stock icon of the system, shared and never freed.
        let stock = unsafe { LoadIconW(None, IDI_APPLICATION) }.unwrap();
        let pale = paused_icon(stock).expect("a paused icon");
        let size = |i: HICON| {
            let info = IconBitmaps::of(i).unwrap();
            let mut bm = BITMAP::default();
            // SAFETY: as in `paused_icon`.
            unsafe {
                GetObjectW(
                    info.0.hbmColor.into(),
                    size_of::<BITMAP>() as i32,
                    Some((&raw mut bm).cast()),
                )
            };
            (bm.bmWidth, bm.bmHeight)
        };
        assert_eq!(size(pale), size(stock));
        // SAFETY: made by `paused_icon` for this test.
        let _ = unsafe { DestroyIcon(pale) };
    }
}
