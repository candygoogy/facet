//! Which window is in front, said for the log as "class exe": what a window that opens
//! found in the foreground.

use windows::Win32::Foundation::{CloseHandle, HWND};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetForegroundWindow, GetWindowThreadProcessId,
};

/// The foreground window now, as "class exe" for the log.
pub fn foreground_now() -> String {
    // SAFETY: plain call.
    describe(unsafe { GetForegroundWindow() }.0 as isize)
}

/// `hwnd` as "class exe", for the log; "none" for no window.
fn describe(hwnd: isize) -> String {
    if hwnd == 0 {
        return "none".to_owned();
    }
    format!("{} {}", class_name(hwnd), exe_name(hwnd))
}

/// The window class of `hwnd`, for the log; empty when it cannot be read.
fn class_name(hwnd: isize) -> String {
    let mut buf = [0u16; 128];
    // SAFETY: `buf` is a live local; an invalid handle returns 0.
    let len = unsafe { GetClassNameW(HWND(hwnd as *mut _), &mut buf) };
    String::from_utf16_lossy(buf.get(..len.max(0) as usize).unwrap_or_default())
}

/// The file name of the program that owns `hwnd` (no folder), for the log; empty when it
/// cannot be read.
fn exe_name(hwnd: isize) -> String {
    let mut pid = 0;
    // SAFETY: plain call; an invalid handle leaves `pid` 0.
    unsafe { GetWindowThreadProcessId(HWND(hwnd as *mut _), Some(&mut pid)) };
    if pid == 0 {
        return String::new();
    }
    // SAFETY: plain query; the handle is closed before returning.
    let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
    else {
        return String::new();
    };
    let mut buf = [0u16; 512];
    let mut len = buf.len() as u32;
    // SAFETY: `process` is a valid handle; `buf` holds `len` UTF-16 code units.
    let ok = unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    }
    .is_ok();
    // SAFETY: `process` came from `OpenProcess` and is not used afterwards.
    let _ = unsafe { CloseHandle(process) };
    if !ok {
        return String::new();
    }
    let path = String::from_utf16_lossy(buf.get(..len as usize).unwrap_or_default());
    path.rsplit(['\\', '/'])
        .next()
        .unwrap_or_default()
        .to_owned()
}
