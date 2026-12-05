//! The shell's own surfaces (Start, Search, the notification centre, quick settings): which
//! one is the foreground window, and the documented means the overlay has to dismiss one
//! it opened over. They live in a z-band above every desktop window, so the overlay's
//! frozen picture of them can only be selected once they are gone.

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

use windows::Win32::Foundation::{HANDLE, HWND};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_ESCAPE, VK_LCONTROL, VK_LMENU, VK_LWIN, VK_RCONTROL, VK_RMENU, VK_RWIN,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
use windows::core::PWSTR;

/// A shell surface, by the program that draws it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellSurface {
    /// `StartMenuExperienceHost.exe`: the Start menu.
    Start,
    /// `SearchHost.exe`: Search (also Start once something is typed).
    Search,
    /// `ShellExperienceHost.exe`: the notification centre, the calendar flyout and quick
    /// settings on earlier Windows 11 builds.
    ShellExperience,
    /// `ShellHost.exe`: quick settings and the notification centre on newer builds.
    ShellHost,
}

impl ShellSurface {
    /// The surface a program file named `image` (a file name, any case) draws; `None` for
    /// every other program, Explorer (the taskbar, the desktop) among them.
    pub fn from_image(image: &str) -> Option<ShellSurface> {
        const SURFACES: [(&str, ShellSurface); 4] = [
            ("StartMenuExperienceHost.exe", ShellSurface::Start),
            ("SearchHost.exe", ShellSurface::Search),
            ("ShellExperienceHost.exe", ShellSurface::ShellExperience),
            ("ShellHost.exe", ShellSurface::ShellHost),
        ];
        SURFACES
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(image))
            .map(|(_, s)| *s)
    }

    /// The program's file name, for the log.
    pub fn name(self) -> &'static str {
        match self {
            ShellSurface::Start => "StartMenuExperienceHost",
            ShellSurface::Search => "SearchHost",
            ShellSurface::ShellExperience => "ShellExperienceHost",
            ShellSurface::ShellHost => "ShellHost",
        }
    }
}

/// The shell surface window `hwnd` belongs to, from its process's program file; `None` for
/// any other window, or one whose process cannot be queried.
pub fn shell_surface_of(hwnd: isize) -> Option<ShellSurface> {
    if hwnd == 0 {
        return None;
    }
    let mut pid = 0;
    // SAFETY: plain call; an invalid window handle leaves `pid` 0.
    unsafe { GetWindowThreadProcessId(HWND(hwnd as *mut _), Some(&mut pid)) };
    if pid == 0 {
        return None;
    }
    // SAFETY: plain call; the handle is owned below. Query access only, which any process
    // of this user's session (packaged ones included) grants.
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    // SAFETY: a handle just returned, owned by nothing else.
    let process = unsafe { OwnedHandle::from_raw_handle(h.0) };
    let mut buf = [0u16; 1024];
    let mut len = u32::try_from(buf.len()).ok()?;
    // SAFETY: `process` has query access; the buffer holds `len` units, which the call is
    // told, and it writes the length back.
    unsafe {
        QueryFullProcessImageNameW(
            HANDLE(process.as_raw_handle()),
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    }
    .ok()?;
    let path = String::from_utf16_lossy(buf.get(..len as usize)?);
    let file = path.rsplit(['\\', '/']).next()?;
    ShellSurface::from_image(file)
}

/// Whether Win, Ctrl or Alt is down now (Windows' own key state): an Esc sent then would be
/// a shortcut (Win+Esc, Ctrl+Esc, Alt+Esc, Ctrl+Shift+Esc), not an Esc.
pub fn shortcut_modifiers_held() -> bool {
    [
        VK_LWIN,
        VK_RWIN,
        VK_LCONTROL,
        VK_RCONTROL,
        VK_LMENU,
        VK_RMENU,
    ]
    .iter()
    // SAFETY: plain call.
    .any(|vk| unsafe { GetAsyncKeyState(i32::from(vk.0)) } < 0)
}

/// Sends one Esc press (down and up, in one call, so no other input comes between them) to
/// close the shell surface `shell`, only while `shell` is the foreground window, so the key
/// cannot reach another program. It is tagged as snip's own, so snip's keyboard hook hands
/// it on and the overlay does not take it as its own Esc.
///
/// The slow check (whose process the window is) comes first and the foreground is read
/// again just before the send, so the gap in which Start could close by itself and another
/// window come forward is as short as it can be; it cannot be closed, since Windows
/// delivers the key to whatever is in front when it handles it. The foreground right
/// after the send is returned, so the caller can log a change.
/// `None` when nothing was sent.
pub fn send_escape_to_shell(shell: isize) -> Option<isize> {
    let foreground = || {
        // SAFETY: plain call.
        unsafe { GetForegroundWindow() }.0 as isize
    };
    if shell == 0 || shell_surface_of(shell).is_none() || foreground() != shell {
        return None;
    }
    if crate::keys::send_own_key(VK_ESCAPE.0) != 2 {
        return None;
    }
    Some(foreground())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_shells_own_surfaces_count_whatever_the_case() {
        assert_eq!(
            ShellSurface::from_image("StartMenuExperienceHost.exe"),
            Some(ShellSurface::Start)
        );
        assert_eq!(
            ShellSurface::from_image("searchhost.EXE"),
            Some(ShellSurface::Search)
        );
        assert_eq!(
            ShellSurface::from_image("ShellExperienceHost.exe"),
            Some(ShellSurface::ShellExperience)
        );
        assert_eq!(
            ShellSurface::from_image("ShellHost.exe"),
            Some(ShellSurface::ShellHost)
        );
        // The taskbar and the desktop are Explorer's: the overlay can go above them.
        for other in ["explorer.exe", "notepad.exe", "StartMenuExperienceHost", ""] {
            assert_eq!(ShellSurface::from_image(other), None, "{other}");
        }
    }
}
