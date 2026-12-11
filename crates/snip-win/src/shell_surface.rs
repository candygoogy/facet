//! The shell's own surfaces (Start, Search, the notification centre, quick settings): which
//! one is the foreground window, and the documented means the overlay has to dismiss one
//! it opened over. They live in a z-band above every desktop window, so the overlay's
//! frozen picture of them can only be selected once they are gone.

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HANDLE, HWND};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmFlush, DwmGetWindowAttribute};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_ESCAPE, VK_LCONTROL, VK_LMENU, VK_LWIN, VK_RCONTROL, VK_RMENU, VK_RWIN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetForegroundWindow, GetWindowThreadProcessId, IsWindowVisible,
    SPI_GETCLIENTAREAANIMATION, SPI_SETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    SystemParametersInfoW,
};
use windows::core::{BOOL, PCWSTR, PWSTR, w};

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
    const SURFACES: [(&'static str, ShellSurface); 4] = [
        ("StartMenuExperienceHost.exe", ShellSurface::Start),
        ("SearchHost.exe", ShellSurface::Search),
        ("ShellExperienceHost.exe", ShellSurface::ShellExperience),
        ("ShellHost.exe", ShellSurface::ShellHost),
    ];

    /// The surface a program file named `image` (a file name, any case) draws; `None` for
    /// every other program, Explorer (the taskbar, the desktop) among them.
    pub fn from_image(image: &str) -> Option<ShellSurface> {
        Self::SURFACES
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(image))
            .map(|(_, s)| *s)
    }

    /// Matches a UTF-16 full path or file name against the known ASCII shell executables
    /// without allocating a `String`.
    fn from_path_utf16(path: &[u16]) -> Option<ShellSurface> {
        let file = match path
            .iter()
            .rposition(|&u| u == u16::from(b'\\') || u == u16::from(b'/'))
        {
            Some(pos) => &path[pos + 1..],
            None => path,
        };
        Self::SURFACES
            .iter()
            .find(|(name, _)| {
                let bytes = name.as_bytes();
                file.len() == bytes.len()
                    && file
                        .iter()
                        .zip(bytes)
                        .all(|(&u, &b)| u <= 0x7F && (u as u8).eq_ignore_ascii_case(&b))
            })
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

/// Small LRU cache of `(hwnd, pid) -> Option<ShellSurface>` so repeated overlay opens over
/// the same desktop window skip `OpenProcess` + `QueryFullProcessImageNameW` (and any AV
/// kernel `ObRegisterCallbacks` overhead on `OpenProcess`). A live `HWND` owned by `pid`
/// keeps the same executable image; if either `hwnd` or `pid` changes, it misses cleanly.
static SHELL_SURFACE_CACHE: Mutex<[(isize, u32, Option<ShellSurface>); 8]> =
    Mutex::new([(0, 0, None); 8]);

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
    {
        let mut cache = crate::lock(&SHELL_SURFACE_CACHE);
        if let Some(pos) = cache.iter().position(|&(h, p, _)| h == hwnd && p == pid) {
            let entry = cache[pos];
            if pos > 0 {
                cache.copy_within(0..pos, 1);
                cache[0] = entry;
            }
            return entry.2;
        }
    }
    let surface = query_shell_surface_pid(pid);
    {
        let mut cache = crate::lock(&SHELL_SURFACE_CACHE);
        let last = cache.len() - 1;
        cache.copy_within(0..last, 1);
        cache[0] = (hwnd, pid, surface);
    }
    surface
}

fn query_shell_surface_pid(pid: u32) -> Option<ShellSurface> {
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
    ShellSurface::from_path_utf16(buf.get(..len as usize)?)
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

/// The taskbar's overflow of hidden icons while it shows (Windows 11's XAML flyout,
/// `TopLevelWindowForOverflowXamlIsland`, or Windows 10's `NotifyIconOverflowWindow`): its
/// window, or `None`. Explorer keeps the window and hides it when the flyout closes.
pub fn overflow_flyout() -> Option<isize> {
    [
        w!("TopLevelWindowForOverflowXamlIsland"),
        w!("NotifyIconOverflowWindow"),
    ]
    .into_iter()
    // SAFETY: plain calls with static NUL-terminated class names.
    .filter_map(|class| unsafe { FindWindowW(class, PCWSTR::null()) }.ok())
    .find(|&h| shows(h))
    .map(|h| h.0 as isize)
}

/// Visible and not cloaked.
fn shows(h: HWND) -> bool {
    let mut cloaked = 0u32;
    // SAFETY: plain query; DWMWA_CLOAKED writes one u32 to the pointer, whose size is given.
    unsafe {
        IsWindowVisible(h).as_bool()
            && !(DwmGetWindowAttribute(
                h,
                DWMWA_CLOAKED,
                (&raw mut cloaked).cast(),
                size_of::<u32>() as u32,
            )
            .is_ok()
                && cloaked != 0)
    }
}

/// What [`clear_overflow_flyout`] found and did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OverflowClear {
    /// The flyout was the foreground window, so an Esc was sent to close it.
    pub sent_escape: bool,
    /// It was gone (hidden or cloaked) within the wait.
    pub gone: bool,
    /// How long it was waited for, in microseconds.
    pub waited_us: u64,
}

/// Clears the overflow of hidden icons `flyout` ([`overflow_flyout`]) off the screen before
/// a capture started from the tray icon in it: one Esc if it is still the foreground window
/// (sent as [`send_escape_to_shell`] sends it, the foreground read again just before), then
/// up to `wait` for Explorer to hide it (it also closes by itself once an icon's click
/// takes the foreground away), then one composition so a freeze no longer holds it.
pub fn clear_overflow_flyout(flyout: isize, wait: Duration) -> OverflowClear {
    let h = HWND(flyout as *mut _);
    // SAFETY: plain call.
    let foreground = || unsafe { GetForegroundWindow() }.0 as isize;
    let sent_escape = foreground() == flyout
        && !shortcut_modifiers_held()
        && crate::keys::send_own_key(VK_ESCAPE.0) == 2;
    let start = Instant::now();
    let mut gone = !shows(h);
    while !gone && start.elapsed() < wait {
        std::thread::sleep(Duration::from_millis(2));
        gone = !shows(h);
    }
    let waited_us = u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX);
    // SAFETY: plain call. On failure the freeze may hold the flyout's last frame.
    let _ = unsafe { DwmFlush() };
    OverflowClear {
        sent_escape,
        gone,
        waited_us,
    }
}

#[derive(Debug, Default)]
struct SuppressState {
    count: usize,
}

impl SuppressState {
    const fn new() -> Self {
        Self { count: 0 }
    }

    fn acquire(
        &mut self,
        read: impl FnOnce() -> Option<bool>,
        write: impl FnOnce(bool) -> bool,
    ) -> bool {
        if self.count > 0 {
            self.count = self.count.saturating_add(1);
            return true;
        }
        if read() != Some(true) {
            return false;
        }
        if !write(false) {
            return false;
        }
        self.count = 1;
        true
    }

    fn release(&mut self, write: impl FnOnce(bool) -> bool) {
        if self.count == 0 {
            return;
        }
        self.count -= 1;
        if self.count == 0 {
            let _ = write(true);
        }
    }

    fn is_suppressed(&self) -> bool {
        self.count > 0
    }
}

static ANIM_SUPPRESS: Mutex<SuppressState> = Mutex::new(SuppressState::new());
static ANIM_SUPPRESSED: AtomicBool = AtomicBool::new(false);

fn read_client_area_animation() -> Option<bool> {
    let mut on = BOOL(0);
    // SAFETY: `SPI_GETCLIENTAREAANIMATION` writes one `BOOL` to `pvParam`, and `on` is a valid
    // live local for the duration of the call.
    unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&raw mut on).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    }
    .ok()
    .map(|()| on.as_bool())
}

fn write_client_area_animation(enabled: bool) -> bool {
    let param = enabled.then(|| core::ptr::without_provenance_mut(1));
    // SAFETY: `SPI_SETCLIENTAREAANIMATION` takes its `BOOL` value directly in `pvParam`
    // (`None` for `FALSE`, `1` for `TRUE`), not as a dereferenced pointer; `fWinIni = 0` keeps
    // the change in memory without writing the registry or broadcasting `WM_SETTINGCHANGE`.
    unsafe {
        SystemParametersInfoW(
            SPI_SETCLIENTAREAANIMATION,
            0,
            param,
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    }
    .is_ok()
}

/// RAII guard that temporarily disables Windows' in-memory client-area animations
/// (`SPI_SETCLIENTAREAANIMATION` with `fWinIni = 0`) and restores them when the last active
/// guard drops.
#[derive(Debug)]
pub struct ClientAreaAnimationGuard {
    _private: (),
}

impl Drop for ClientAreaAnimationGuard {
    fn drop(&mut self) {
        let mut state = crate::lock(&ANIM_SUPPRESS);
        state.release(write_client_area_animation);
        ANIM_SUPPRESSED.store(state.is_suppressed(), Ordering::Release);
    }
}

/// Temporarily turns off Windows' client-area animation setting (`SPI_SETCLIENTAREAANIMATION`,
/// in memory only: `fWinIni = 0`, no registry write and no `WM_SETTINGCHANGE` broadcast) while
/// dismissing a shell surface. Returns `None` when animations are already off, unreadable, or
/// cannot be changed; otherwise returns a guard that restores animations when the last active
/// guard drops.
pub fn suppress_client_area_animation() -> Option<ClientAreaAnimationGuard> {
    let mut state = crate::lock(&ANIM_SUPPRESS);
    if state.acquire(read_client_area_animation, write_client_area_animation) {
        ANIM_SUPPRESSED.store(state.is_suppressed(), Ordering::Release);
        Some(ClientAreaAnimationGuard { _private: () })
    } else {
        None
    }
}

/// Whether a [`ClientAreaAnimationGuard`] is currently suppressing Windows' client-area
/// animation setting.
pub(crate) fn is_client_area_animation_suppressed() -> bool {
    ANIM_SUPPRESSED.load(Ordering::Acquire)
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

    #[test]
    fn utf16_path_matching_avoids_allocation_and_matches_case_insensitively() {
        let to_u16 = |s: &str| s.encode_utf16().collect::<Vec<_>>();
        assert_eq!(
            ShellSurface::from_path_utf16(&to_u16(
                r"C:\Windows\SystemApps\Microsoft.Windows.StartMenuExperienceHost\StartMenuExperienceHost.exe"
            )),
            Some(ShellSurface::Start)
        );
        assert_eq!(
            ShellSurface::from_path_utf16(&to_u16("C:/Windows/System32/SEARCHHOST.EXE")),
            Some(ShellSurface::Search)
        );
        assert_eq!(
            ShellSurface::from_path_utf16(&to_u16("ShellHost.exe")),
            Some(ShellSurface::ShellHost)
        );
        for other in [
            r"C:\Windows\explorer.exe",
            r"C:\Windows\ShellHost.exe\",
            "ShellHost.exé",
            "",
        ] {
            assert_eq!(
                ShellSurface::from_path_utf16(&to_u16(other)),
                None,
                "{other}"
            );
        }
    }

    #[test]
    fn suppress_state_refcounts_overlapping_guards() {
        let mut state = SuppressState::new();
        let mut reads = 0usize;
        let mut writes = Vec::new();

        assert!(state.acquire(
            || {
                reads += 1;
                Some(true)
            },
            |enabled| {
                writes.push(enabled);
                true
            },
        ));
        assert!(state.is_suppressed());
        assert_eq!(reads, 1);
        assert_eq!(writes, vec![false]);

        assert!(state.acquire(
            || {
                reads += 1;
                Some(true)
            },
            |enabled| {
                writes.push(enabled);
                true
            },
        ));
        assert!(state.is_suppressed());
        assert_eq!(reads, 1);
        assert_eq!(writes, vec![false]);

        state.release(|enabled| {
            writes.push(enabled);
            true
        });
        assert!(state.is_suppressed());
        assert_eq!(writes, vec![false]);

        state.release(|enabled| {
            writes.push(enabled);
            true
        });
        assert!(!state.is_suppressed());
        assert_eq!(writes, vec![false, true]);
    }

    #[test]
    fn suppress_state_skips_when_already_off_or_unreadable() {
        for initial in [Some(false), None] {
            let mut state = SuppressState::new();
            let mut writes = Vec::new();

            assert!(!state.acquire(
                || initial,
                |enabled| {
                    writes.push(enabled);
                    true
                },
            ));
            assert!(!state.is_suppressed());
            assert!(writes.is_empty());
        }
    }

    #[test]
    fn suppress_state_stays_inactive_on_write_failure() {
        let mut state = SuppressState::new();
        let mut writes = Vec::new();

        assert!(!state.acquire(
            || Some(true),
            |enabled| {
                writes.push(enabled);
                false
            },
        ));
        assert!(!state.is_suppressed());
        assert_eq!(writes, vec![false]);

        state.release(|enabled| {
            writes.push(enabled);
            true
        });
        assert!(!state.is_suppressed());
        assert_eq!(writes, vec![false]);
    }
}
