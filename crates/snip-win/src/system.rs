//! Queries about the system: DPI awareness, look, folders, monitors and the input desktop.
//! Also the small window helpers the other modules share.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use snip_geometry::{Layout, Monitor, MonitorId, Rect};
use windows::Foundation::TypedEventHandler;
use windows::Media::Ocr::OcrEngine;
use windows::UI::ViewManagement::{UIColorType, UISettings};
use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
    DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO,
    DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SOURCE_DEVICE_NAME,
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS,
    QueryDisplayConfig,
};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_CLASS_ALREADY_EXISTS, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, FILETIME,
    HANDLE, HWND, LPARAM, RECT, WIN32_ERROR, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    COLOR_3DFACE, COLOR_BTNFACE, COLOR_BTNTEXT, COLOR_GRAYTEXT, COLOR_HIGHLIGHT,
    COLOR_HIGHLIGHTTEXT, COLOR_HOTLIGHT, COLOR_WINDOW, COLOR_WINDOWTEXT, EnumDisplayMonitors,
    GetMonitorInfoW, GetSysColor, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MONITORINFOEXW, MonitorFromRect, MonitorFromWindow, SYS_COLOR_INDEX,
};
use windows::Win32::System::Com::{
    COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::Console::{
    ATTACH_PARENT_PROCESS, AttachConsole, FreeConsole, GetStdHandle, STD_OUTPUT_HANDLE,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS, GetUserObjectInformationW,
    OpenInputDesktop, UOI_NAME,
};
use windows::Win32::System::Threading::{
    ABOVE_NORMAL_PRIORITY_CLASS, AVRT_PRIORITY_HIGH, AttachThreadInput,
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, AvSetMmThreadPriority,
    BELOW_NORMAL_PRIORITY_CLASS, GetCurrentProcess, GetCurrentThread, GetCurrentThreadId,
    GetPriorityClass, GetProcessTimes, GetThreadPriority, IDLE_PRIORITY_CLASS,
    NORMAL_PRIORITY_CLASS, OpenProcess, PROCESS_CREATION_FLAGS, PROCESS_NAME_WIN32,
    PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
    PROCESS_POWER_THROTTLING_STATE, PROCESS_QUERY_LIMITED_INFORMATION, ProcessPowerThrottling,
    QueryFullProcessImageNameW, SetPriorityClass, SetProcessInformation, SetThreadPriority,
    THREAD_PRIORITY, THREAD_PRIORITY_HIGHEST,
};
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::HiDpi::{
    AreDpiAwarenessContextsEqual, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor,
    GetDpiForSystem, GetThreadDpiAwarenessContext, MDT_EFFECTIVE_DPI,
    SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};
use windows::Win32::UI::Shell::{
    FOLDERID_Screenshots, FOLDERID_Videos, KF_FLAG_DONT_VERIFY, QUERY_USER_NOTIFICATION_STATE,
    QUNS_ACCEPTS_NOTIFICATIONS, QUNS_APP, QUNS_BUSY, QUNS_NOT_PRESENT, QUNS_PRESENTATION_MODE,
    QUNS_QUIET_TIME, QUNS_RUNNING_D3D_FULL_SCREEN, SHGetKnownFolderPath,
    SHQueryUserNotificationState, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CURSOR_SHOWING, CURSOR_SUPPRESSED, CURSORINFO, CreateWindowExW, DispatchMessageW,
    GUITHREADINFO, GetClipCursor, GetCursorInfo, GetForegroundWindow, GetGUIThreadInfo,
    GetMessageW, GetSystemMetrics, GetWindowThreadProcessId, HWND_MESSAGE, IsIconic, IsWindow,
    IsWindowVisible, MSG, PostMessageW, RegisterClassW, SM_CMONITORS, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SPI_GETCLIENTAREAANIMATION,
    SPI_GETHIGHCONTRAST, SPI_GETMOUSEHOVERTIME, SPI_SETWORKAREA, SW_RESTORE, SW_SHOWNORMAL,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SetForegroundWindow, ShowWindow, SystemParametersInfoW,
    TranslateMessage, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_SETTINGCHANGE, WNDCLASSW, WNDPROC,
    WS_EX_TOOLWINDOW, WS_OVERLAPPED,
};
use windows::core::{BOOL, GUID, HSTRING, IInspectable, PCWSTR, PWSTR, s, w};

use crate::WinError;

/// Windows' default accent colour, #0078D4, as BGRA. Used when the accent cannot be read.
const DEFAULT_ACCENT: [u8; 4] = [0xD4, 0x78, 0x00, 0xFF];

/// Makes the process per-monitor DPI aware (version 2), so every coordinate is in physical
/// pixels. Succeeds as well when the process already has that awareness.
pub fn set_dpi_awareness() -> Result<(), WinError> {
    // One call at a time: while another thread's sets it (tests start many at once), Windows
    // refuses this one before it says that the process has it.
    static SETTING: Mutex<()> = Mutex::new(());
    let _one = crate::lock(&SETTING);
    // SAFETY: the argument is a constant context Windows defines.
    match unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) } {
        Ok(()) => Ok(()),
        Err(e) => {
            // SAFETY: both contexts are valid: one from Windows, one a defined constant.
            let already = unsafe {
                AreDpiAwarenessContextsEqual(
                    GetThreadDpiAwarenessContext(),
                    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
                )
            };
            if already.as_bool() {
                Ok(())
            } else {
                Err(WinError::from_win("SetProcessDpiAwarenessContext", &e))
            }
        }
    }
}

/// The language tags of the installed Windows OCR recognisers.
pub fn ocr_languages() -> Vec<String> {
    let Ok(list) = OcrEngine::AvailableRecognizerLanguages() else {
        return Vec::new();
    };
    list.into_iter()
        .filter_map(|l| l.LanguageTag().ok())
        .map(|t| t.to_string_lossy())
        .collect()
}

/// Windows' "Animation effects" setting. True when it cannot be read, or while
/// [`crate::ClientAreaAnimationGuard`] is temporarily suppressing it on Windows' side.
pub fn animations_enabled() -> bool {
    if crate::shell_surface::is_client_area_animation_suppressed() {
        return true;
    }
    let mut on = BOOL(1);
    // SAFETY: SPI_GETCLIENTAREAANIMATION writes one BOOL to the pointer, which is valid.
    let read = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&raw mut on).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    read.is_err() || on.as_bool()
}

/// How long the pointer must rest over something before its tooltip shows: Windows' mouse
/// hover time (`SPI_GETMOUSEHOVERTIME`), 400 ms when it cannot be read.
pub fn mouse_hover_time() -> std::time::Duration {
    let mut ms: u32 = 400;
    // SAFETY: SPI_GETMOUSEHOVERTIME writes one UINT to the pointer, which is valid.
    let read = unsafe {
        SystemParametersInfoW(
            SPI_GETMOUSEHOVERTIME,
            0,
            Some((&raw mut ms).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    if read.is_err() || ms == 0 {
        ms = 400;
    }
    std::time::Duration::from_millis(u64::from(ms))
}

/// Runs `f` on this thread inside COM's multithreaded apartment, joined for the call and
/// left after it: for a thread of snip's own that reads WinRT (`UISettings`) before any
/// other code on it has chosen an apartment. A thread already in an apartment keeps it.
pub fn with_mta<T>(f: impl FnOnce() -> T) -> T {
    // SAFETY: plain call; balanced by CoUninitialize below when it succeeded.
    let joined = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    let out = f();
    if joined {
        // SAFETY: matches the successful CoInitializeEx above, on this thread; `f` has
        // returned, and what it made of COM's is gone with it.
        unsafe { CoUninitialize() };
    }
    out
}

/// When this process was created, in microseconds since 1970 (the clock
/// `GetSystemTimePreciseAsFileTime` reads); `None` when Windows does not say.
pub fn process_created_unix_us() -> Option<u128> {
    /// From 1601 (FILETIME's start) to 1970, in 100 ns units.
    const UNIX_EPOCH_100NS: u64 = 116_444_736_000_000_000;
    let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: the pseudo handle needs no closing; the four are live locals the call writes.
    unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    }
    .ok()?;
    let ticks = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
    Some(u128::from(ticks.checked_sub(UNIX_EPOCH_100NS)? / 10))
}

/// Reads a `REG_DWORD` value from `HKCU\...\Themes\Personalize` in one call with no heap
/// allocations.
fn read_personalize_dword(name: PCWSTR) -> Option<u32> {
    let mut value = 0u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: static NUL-terminated wide strings; `value` holds `size` (4) bytes and
    // `RRF_RT_REG_DWORD` ensures Windows writes a 4-byte DWORD on success.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            name,
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut value).cast()),
            Some(&mut size),
        )
    };
    (status == ERROR_SUCCESS && size == size_of::<u32>() as u32).then_some(value)
}

/// True when Windows' app mode is dark. False when it cannot be read.
pub fn is_dark_mode() -> bool {
    read_personalize_dword(w!("AppsUseLightTheme")) == Some(0)
}

/// Windows' "Transparency effects" setting (Personalisation > Colours). True when it cannot
/// be read, as that is Windows' default.
pub fn transparency_effects_enabled() -> bool {
    read_personalize_dword(w!("EnableTransparency")) != Some(0)
}

/// Windows' battery saver (energy saver) is on (`SYSTEM_POWER_STATUS::SystemStatusFlag`).
/// False when it cannot be read.
pub fn energy_saver_on() -> bool {
    let mut status = SYSTEM_POWER_STATUS::default();
    // SAFETY: `status` is a live local the call writes into.
    let read = unsafe { GetSystemPowerStatus(&mut status) };
    read.is_ok() && status.SystemStatusFlag == 1
}

/// Whether snip's panels may be acrylic, as WinUI decides for its in-app acrylic: Windows'
/// "Transparency effects" on and the energy saver off; otherwise they are opaque.
pub fn acrylic_allowed() -> bool {
    transparency_effects_enabled() && !energy_saver_on()
}

/// The shade of Windows' accent colour that WinUI uses for accent glyphs and marks
/// (AccentTextFillColorPrimary): AccentLight2 in dark mode, AccentDark1 in light mode. As
/// BGRA; the shades of Windows' default blue when it cannot be read.
pub fn accent_color_for_theme(dark: bool) -> [u8; 4] {
    let (kind, fallback) = if dark {
        (UIColorType::AccentLight2, [0xFF, 0xC2, 0x4C, 0xFF])
    } else {
        (UIColorType::AccentDark1, [0xB8, 0x5F, 0x00, 0xFF])
    };
    match UISettings::new().and_then(|s| s.GetColorValue(kind)) {
        Ok(c) => [c.B, c.G, c.R, c.A],
        Err(_) => fallback,
    }
}

/// Windows' WinUI 3 accent text shades (`AccentTextFillColorPrimary`, `Secondary`, `Tertiary`)
/// for dark or light mode, each as `[r, g, b]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccentTextColors {
    /// `AccentTextFillColorPrimary`: `AccentLight3` in dark mode, `AccentDark2` in light mode.
    pub primary: [u8; 3],
    /// `AccentTextFillColorSecondary` (hover): `AccentLight3` in dark mode, `AccentDark3` in
    /// light mode.
    pub secondary: [u8; 3],
    /// `AccentTextFillColorTertiary` (pressed): `AccentLight2` in dark mode, `AccentDark1` in
    /// light mode.
    pub tertiary: [u8; 3],
}

impl AccentTextColors {
    /// Fallback accent text shades derived from Windows' default blue (`#0078D4`).
    pub const fn fallback(dark: bool) -> AccentTextColors {
        if dark {
            AccentTextColors {
                primary: [0x99, 0xEB, 0xFF],
                secondary: [0x99, 0xEB, 0xFF],
                tertiary: [0x4C, 0xC2, 0xFF],
            }
        } else {
            AccentTextColors {
                primary: [0x00, 0x3E, 0x92],
                secondary: [0x00, 0x1A, 0x68],
                tertiary: [0x00, 0x5F, 0xB8],
            }
        }
    }
}

/// Reads Windows' WinUI 3 accent colour (as BGRA) and accent text shades for `dark` mode in
/// a single `UISettings` query. Falls back to Windows' default blue when `UISettings` is
/// unavailable.
pub fn theme_accent_colors(dark: bool) -> ([u8; 4], AccentTextColors) {
    let fallback_text = AccentTextColors::fallback(dark);
    let fallback_bgra = if dark {
        [0xFF, 0xC2, 0x4C, 0xFF]
    } else {
        [0xB8, 0x5F, 0x00, 0xFF]
    };
    let Ok(settings) = UISettings::new() else {
        return (fallback_bgra, fallback_text);
    };
    let read_rgb = |kind: UIColorType, def: [u8; 3]| -> [u8; 3] {
        settings
            .GetColorValue(kind)
            .map_or(def, |c| [c.R, c.G, c.B])
    };
    let read_bgra_and_rgb = |kind: UIColorType, def_bgra: [u8; 4], def_rgb: [u8; 3]| {
        settings
            .GetColorValue(kind)
            .map_or((def_bgra, def_rgb), |c| {
                ([c.B, c.G, c.R, c.A], [c.R, c.G, c.B])
            })
    };
    if dark {
        let light3 = read_rgb(UIColorType::AccentLight3, fallback_text.primary);
        let (bgra, light2) = read_bgra_and_rgb(
            UIColorType::AccentLight2,
            fallback_bgra,
            fallback_text.tertiary,
        );
        (
            bgra,
            AccentTextColors {
                primary: light3,
                secondary: light3,
                tertiary: light2,
            },
        )
    } else {
        let primary = read_rgb(UIColorType::AccentDark2, fallback_text.primary);
        let secondary = read_rgb(UIColorType::AccentDark3, fallback_text.secondary);
        let (bgra, tertiary) = read_bgra_and_rgb(
            UIColorType::AccentDark1,
            fallback_bgra,
            fallback_text.tertiary,
        );
        (
            bgra,
            AccentTextColors {
                primary,
                secondary,
                tertiary,
            },
        )
    }
}

/// Reads Windows' WinUI 3 accent text shades for `dark` mode in a single `UISettings` query.
/// Falls back to Windows' default blue shades when `UISettings` is unavailable.
pub fn accent_text_colors_for_theme(dark: bool) -> AccentTextColors {
    theme_accent_colors(dark).1
}

/// Active Windows High Contrast system colours, each as `[r, g, b]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HighContrastColors {
    /// `COLOR_WINDOW`: window and surface background.
    pub window: [u8; 3],
    /// `COLOR_WINDOWTEXT`: primary text and surface borders.
    pub window_text: [u8; 3],
    /// `COLOR_HIGHLIGHT`: selected, hovered and accent fill.
    pub highlight: [u8; 3],
    /// `COLOR_HIGHLIGHTTEXT`: text on [`HighContrastColors::highlight`].
    pub highlight_text: [u8; 3],
    /// `COLOR_GRAYTEXT`: disabled text and strokes.
    pub gray_text: [u8; 3],
    /// `COLOR_HOTLIGHT`: hyperlink text.
    pub hotlight: [u8; 3],
    /// `COLOR_BTNFACE`: control face fill.
    pub btn_face: [u8; 3],
    /// `COLOR_BTNTEXT`: control text and borders.
    pub btn_text: [u8; 3],
    /// `COLOR_3DFACE`: 3D face fill.
    pub face_3d: [u8; 3],
}

/// Decodes a Win32 `COLORREF` (`0x00BBGGRR`) into `[r, g, b]`.
fn colorref_to_rgb(c: u32) -> [u8; 3] {
    [
        (c & 0xff) as u8,
        ((c >> 8) & 0xff) as u8,
        ((c >> 16) & 0xff) as u8,
    ]
}

fn sys_color(index: SYS_COLOR_INDEX) -> [u8; 3] {
    // SAFETY: `GetSysColor` is a pure read-only query taking a valid `SYS_COLOR_INDEX` constant.
    colorref_to_rgb(unsafe { GetSysColor(index) })
}

/// Returns Windows' active High Contrast colours when High Contrast mode is enabled
/// (`SPI_GETHIGHCONTRAST` has `HCF_HIGHCONTRASTON`), or `None` otherwise.
pub fn high_contrast_colors() -> Option<HighContrastColors> {
    let mut hc = HIGHCONTRASTW {
        cbSize: size_of::<HIGHCONTRASTW>() as u32,
        dwFlags: Default::default(),
        lpszDefaultScheme: PWSTR::null(),
    };
    // SAFETY: `hc` is a live local whose `cbSize` is initialized to `size_of::<HIGHCONTRASTW>()`
    // as required by `SPI_GETHIGHCONTRAST`.
    let read = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            hc.cbSize,
            Some((&raw mut hc).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    if read.is_err() || !hc.dwFlags.contains(HCF_HIGHCONTRASTON) {
        return None;
    }
    Some(HighContrastColors {
        window: sys_color(COLOR_WINDOW),
        window_text: sys_color(COLOR_WINDOWTEXT),
        highlight: sys_color(COLOR_HIGHLIGHT),
        highlight_text: sys_color(COLOR_HIGHLIGHTTEXT),
        gray_text: sys_color(COLOR_GRAYTEXT),
        hotlight: sys_color(COLOR_HOTLIGHT),
        btn_face: sys_color(COLOR_BTNFACE),
        btn_text: sys_color(COLOR_BTNTEXT),
        face_3d: sys_color(COLOR_3DFACE),
    })
}

/// Windows' accent colour as BGRA, or Windows' default blue when it cannot be read.
pub fn accent_color() -> [u8; 4] {
    match UISettings::new().and_then(|s| s.GetColorValue(UIColorType::Accent)) {
        Ok(c) => [c.B, c.G, c.R, c.A],
        Err(_) => DEFAULT_ACCENT,
    }
}

/// Calls a function each time Windows' colours change (dark or light mode, the accent
/// colour), for as long as it is kept: `UISettings.ColorValuesChanged`. Dropping it stops
/// the calls.
pub struct ColourWatch {
    settings: UISettings,
    token: i64,
}

impl ColourWatch {
    /// Calls `changed` after each change, on a thread of Windows' choosing, not the caller's.
    pub fn start(changed: impl Fn() + Send + 'static) -> Result<ColourWatch, WinError> {
        let settings =
            UISettings::new().map_err(|e| WinError::from_win("colour watch: UISettings", &e))?;
        let handler = TypedEventHandler::<UISettings, IInspectable>::new(move |_, _| {
            changed();
            Ok(())
        });
        let token = settings
            .ColorValuesChanged(&handler)
            .map_err(|e| WinError::from_win("colour watch: ColorValuesChanged", &e))?;
        Ok(ColourWatch { settings, token })
    }
}

impl Drop for ColourWatch {
    fn drop(&mut self) {
        let _ = self.settings.RemoveColorValuesChanged(self.token);
    }
}

/// The date and the time of day of `unix` (seconds since 1970) in the PC's time zone, each
/// in the user's own short format ("27/12/2026", "9:12"). `None` for a time Windows cannot
/// show.
pub fn local_date_time(unix: u64) -> Option<(String, String)> {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::Globalization::{
        DATE_SHORTDATE, GetDateFormatEx, GetTimeFormatEx, TIME_NOSECONDS,
    };
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    // 1601 to 1970, and the 100 ns a file time counts in.
    let ticks = unix.checked_add(11_644_473_600)?.checked_mul(10_000_000)?;
    let file = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    // SAFETY: every pointer is to a live local for the length of its call.
    unsafe {
        FileTimeToSystemTime(&file, &mut utc).ok()?;
        SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).ok()?;
    }
    let text = |buf: &[u16], len: i32| {
        // The length counts the closing NUL; 0 is a failure.
        let len = usize::try_from(len).ok()?.checked_sub(1)?;
        Some(String::from_utf16_lossy(buf.get(..len)?))
    };
    let (mut date, mut time) = ([0u16; 80], [0u16; 80]);
    // SAFETY: `local` is a live, valid time and each buffer passes its own length. No locale
    // name is the user's default one, no format its own format.
    let (d, t) = unsafe {
        (
            GetDateFormatEx(
                PCWSTR::null(),
                DATE_SHORTDATE,
                Some(&local),
                PCWSTR::null(),
                Some(&mut date),
                PCWSTR::null(),
            ),
            GetTimeFormatEx(
                PCWSTR::null(),
                TIME_NOSECONDS,
                Some(&local),
                PCWSTR::null(),
                Some(&mut time),
            ),
        )
    };
    Some((text(&date, d)?, text(&time, t)?))
}

/// Hands `address` (a web link, a `mailto:` or a `tel:` address, or one of snip's own fixed
/// `ms-settings:` pages) to Windows to open in the program the user chose for it
/// (`ShellExecuteW` with "open", shown normally). Call it on the UI thread, and only with an
/// address checked to be one of those kinds: Windows opens whatever it is given. Callers
/// percent-encode first ([`snip_text`]'s QR gate does): an address holding anything but
/// printable ASCII, or a character a program could take for the end of its argument or a
/// shell character (`"`, `'`, `<`, `>`, `^`, `|`, `` ` ``, `{`, `}`), is refused.
pub fn open_address(address: &str) -> Result<(), WinError> {
    if !address_is_plain(address) {
        return Err(WinError::failed("ShellExecuteW: address"));
    }
    let file = HSTRING::from(address);
    // SAFETY: both strings are live, NUL-terminated wide strings for the call's length
    // (`w!` is static, `file` lives to the end of the function); no window, parameters or
    // directory are passed, which ShellExecuteW allows.
    let done = unsafe { ShellExecuteW(None, w!("open"), &file, None, None, SW_SHOWNORMAL) };
    // Above 32 is success; 32 or less is an error code (SE_ERR_*, Win32 codes).
    let code = done.0 as usize;
    if code > 32 {
        Ok(())
    } else {
        let code = u32::try_from(code).unwrap_or(0);
        Err(WinError::from_win32("ShellExecuteW", WIN32_ERROR(code)))
    }
}

/// Whether `address` may be handed to Windows: not empty, printable ASCII only, and none
/// of the characters [`open_address`] refuses.
fn address_is_plain(address: &str) -> bool {
    !address.is_empty()
        && address.bytes().all(|b| {
            b.is_ascii_graphic()
                && !matches!(
                    b,
                    b'"' | b'\'' | b'<' | b'>' | b'^' | b'|' | b'`' | b'{' | b'}'
                )
        })
}

/// Opens an Explorer window on the folder holding `file` with `file` selected
/// (`SHOpenFolderAndSelectItems`, its item list from `ILCreateFromPathW`). Initialises COM
/// on the calling thread for the call (single-threaded, as the shell wants); run it on a
/// worker thread: Explorer may take a moment to answer.
pub fn show_in_folder(file: &std::path::Path) -> Result<(), WinError> {
    use windows::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
    };
    use windows::Win32::UI::Shell::{ILCreateFromPathW, ILFree, SHOpenFolderAndSelectItems};
    let name = HSTRING::from(file.as_os_str());
    // SAFETY: plain call; balanced by CoUninitialize below when it succeeded.
    let com =
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.is_ok();
    // SAFETY: `name` is a live NUL-terminated wide string for the call; the item list made
    // is freed once with ILFree. With no child items, the list names the one item to select.
    let done = unsafe {
        let item = ILCreateFromPathW(&name);
        if item.is_null() {
            Err(WinError::failed("ILCreateFromPathW"))
        } else {
            let r = SHOpenFolderAndSelectItems(item, None, 0)
                .map_err(|e| WinError::new("SHOpenFolderAndSelectItems", e.code().0));
            ILFree(Some(item.cast_const()));
            r
        }
    };
    if com {
        // SAFETY: matches the successful CoInitializeEx above, on this thread.
        unsafe { CoUninitialize() };
    }
    done
}

/// Writes `text` to the console of the program that started this one (a terminal running
/// `facet.exe ...`), or to standard output where it was redirected. facet.exe is a windowed
/// program with no console of its own; this one is let go again afterwards, so closing the
/// terminal never ends a Core that keeps running. Nothing happens without either.
pub fn print_to_console(text: &str) {
    use std::io::Write;
    // SAFETY: plain calls; a process with no parent console makes AttachConsole fail, which
    // leaves only a redirected standard output.
    let attached = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) }.is_ok();
    // SAFETY: plain call; the handle is only checked, not closed.
    let std_out =
        unsafe { GetStdHandle(STD_OUTPUT_HANDLE) }.is_ok_and(|h| !h.is_invalid() && !h.0.is_null());
    if std_out {
        let mut out = std::io::stdout();
        let _ = out.write_all(text.as_bytes());
        let _ = out.flush();
    } else if attached
        && let Ok(mut console) = std::fs::OpenOptions::new().write(true).open("CONOUT$")
    {
        let _ = console.write_all(text.as_bytes());
    }
    if attached {
        // SAFETY: plain call; detaches the console attached above.
        let _ = unsafe { FreeConsole() };
    }
}

/// The Screenshots known folder (normally `Pictures\Screenshots`), following redirection.
/// The folder may not exist yet.
pub fn screenshots_folder() -> Result<PathBuf, WinError> {
    known_folder(&FOLDERID_Screenshots, "SHGetKnownFolderPath(Screenshots)")
}

/// The Videos known folder, following redirection. The folder may not exist yet.
pub fn videos_folder() -> Result<PathBuf, WinError> {
    known_folder(&FOLDERID_Videos, "SHGetKnownFolderPath(Videos)")
}

/// Where recordings are saved for the setting `setting`: the Screen Recordings folder in the
/// Videos known folder when it is empty, otherwise the folder it names (an absolute path).
/// The folder is created if it is missing: for a save.
pub fn recordings_folder(setting: &str) -> Result<PathBuf, WinError> {
    let folder = recordings_path(setting)?;
    std::fs::create_dir_all(&folder)
        .map_err(|_| WinError::failed("recordings_folder: cannot create the folder"))?;
    Ok(folder)
}

/// [`recordings_folder`] without touching the disk: where recordings go, to show it.
pub fn recordings_path(setting: &str) -> Result<PathBuf, WinError> {
    recordings_path_in(&videos_folder()?, setting)
}

/// [`recordings_path`] for a given Videos folder.
fn recordings_path_in(videos: &std::path::Path, setting: &str) -> Result<PathBuf, WinError> {
    let setting = setting.trim();
    if setting.is_empty() {
        return Ok(videos.join("Screen Recordings"));
    }
    let path = PathBuf::from(setting);
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(WinError::failed(
            "recordings_folder: the folder setting is not an absolute path",
        ))
    }
}

fn known_folder(id: &GUID, context: &'static str) -> Result<PathBuf, WinError> {
    // SAFETY: `id` points to a valid GUID; no token means the current user.
    let path = unsafe { SHGetKnownFolderPath(id, KF_FLAG_DONT_VERIFY, None) }
        .map_err(|e| WinError::from_win(context, &e))?;
    // SAFETY: on success `path` is a NUL-terminated string Windows allocated.
    let text = OsString::from_wide(unsafe { path.as_wide() });
    // SAFETY: the string came from SHGetKnownFolderPath, which says to free it this way;
    // it is not used afterwards.
    unsafe { CoTaskMemFree(Some(path.0 as *const _)) };
    Ok(PathBuf::from(text))
}

/// Fast display-topology fingerprint checked before serving the cached monitor [`Layout`].
/// Detects monitor hotplug, resolution/arrangement changes, system DPI changes, and explicit
/// [`invalidate_monitors_cache`] calls without invoking `QueryDisplayConfig`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MonitorFingerprint {
    epoch: u64,
    count: i32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    dpi: u32,
}

struct CachedMonitors {
    fingerprint: MonitorFingerprint,
    layout: Layout,
}

/// Hardware display-path identifier for a monitor, matching DirectComposition's
/// `COMPOSITION_TARGET_ID` (`displayAdapterLuid`, `vidPnSourceId`, `vidPnTargetId`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplayTargetKey {
    /// Low 32 bits of the display adapter LUID (`targetInfo.adapterId.LowPart`).
    pub adapter_low: u32,
    /// High 32 bits of the display adapter LUID (`targetInfo.adapterId.HighPart`).
    pub adapter_high: i32,
    /// VidPN source ID (`sourceInfo.id`).
    pub vid_pn_source_id: u32,
    /// VidPN target ID (`targetInfo.id`).
    pub vid_pn_target_id: u32,
}

struct CachedDisplayTargets {
    fingerprint: MonitorFingerprint,
    targets: Vec<(String, DisplayTargetKey)>,
}

static MONITORS_EPOCH: AtomicU64 = AtomicU64::new(0);
static MONITORS_CACHE: Mutex<Option<CachedMonitors>> = Mutex::new(None);
static DISPLAY_TARGETS_CACHE: Mutex<Option<CachedDisplayTargets>> = Mutex::new(None);

/// Invalidates the cached monitor [`Layout`] returned by [`monitors`]. Call this on
/// `WM_DISPLAYCHANGE`, `WM_DPICHANGED`, `WM_SETTINGCHANGE` (`SPI_SETWORKAREA`), or whenever
/// display HDR settings may have changed.
pub fn invalidate_monitors_cache() {
    MONITORS_EPOCH.fetch_add(1, Ordering::AcqRel);
}

/// Invalidates the cached monitor [`Layout`] when a window message indicates a display,
/// HDR, per-monitor DPI, or work-area change (`WM_DISPLAYCHANGE`, `WM_DPICHANGED`, or
/// `WM_SETTINGCHANGE` with `SPI_SETWORKAREA`). Returns `true` when the cache was invalidated.
pub fn invalidate_monitors_if_changed(msg: u32, wparam: usize) -> bool {
    let changed = msg == WM_DISPLAYCHANGE
        || msg == WM_DPICHANGED
        || (msg == WM_SETTINGCHANGE && wparam == SPI_SETWORKAREA.0 as usize);
    if changed {
        invalidate_monitors_cache();
    }
    changed
}

fn monitor_fingerprint() -> MonitorFingerprint {
    // SAFETY: plain read-only system metric queries.
    unsafe {
        MonitorFingerprint {
            epoch: MONITORS_EPOCH.load(Ordering::Acquire),
            count: GetSystemMetrics(SM_CMONITORS),
            x: GetSystemMetrics(SM_XVIRTUALSCREEN),
            y: GetSystemMetrics(SM_YVIRTUALSCREEN),
            w: GetSystemMetrics(SM_CXVIRTUALSCREEN),
            h: GetSystemMetrics(SM_CYVIRTUALSCREEN),
            dpi: GetDpiForSystem(),
        }
    }
}

/// The monitors and their places on the virtual desktop, in physical pixels. Needs
/// [`set_dpi_awareness`] first, or Windows reports scaled coordinates.
///
/// Results are cached against the display topology fingerprint and [`invalidate_monitors_cache`]
/// epoch so repeated queries skip `EnumDisplayMonitors` and `QueryDisplayConfig`.
pub fn monitors() -> Result<Layout, WinError> {
    let fp = monitor_fingerprint();
    {
        let cache = crate::lock(&MONITORS_CACHE);
        if let Some(cached) = cache.as_ref()
            && cached.fingerprint == fp
        {
            return Ok(cached.layout.clone());
        }
    }
    let layout = monitors_uncached()?;
    if MONITORS_EPOCH.load(Ordering::Acquire) == fp.epoch {
        let mut cache = crate::lock(&MONITORS_CACHE);
        *cache = Some(CachedMonitors {
            fingerprint: fp,
            layout: layout.clone(),
        });
    }
    Ok(layout)
}

/// Windows' display scale in percent (100 is 96 DPI) of the monitor that holds the most of
/// `r` (the nearest one when none does), physical pixels; 100 when Windows cannot tell. Two
/// cheap calls with no lock or allocation, for the zone workers.
pub fn scale_percent_of(r: Rect) -> u32 {
    let rc = RECT {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    };
    // SAFETY: `rc` is a valid RECT for the call's duration.
    let monitor = unsafe { MonitorFromRect(&rc, MONITOR_DEFAULTTONEAREST) };
    if monitor.is_invalid() {
        return 100;
    }
    let (mut dpi_x, mut dpi_y) = (0u32, 0u32);
    // SAFETY: `monitor` came from Windows; both pointers are valid.
    if unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }.is_err() {
        return 100;
    }
    ((dpi_x * 100 + 48) / 96).clamp(100, 500)
}

/// The bounds of the monitor that holds the most of `r` (the nearest one when none does),
/// in physical pixels; `None` when Windows cannot tell. Two cheap calls with no lock or
/// allocation, for the window list.
pub fn monitor_bounds_of(r: Rect) -> Option<Rect> {
    monitor_info_of(r).map(|(monitor, _)| monitor)
}

/// The work area (the monitor less the taskbar and docked bars) of the monitor that holds
/// the most of `r` (the nearest one when none does), in physical pixels; `None` when
/// Windows cannot tell. As cheap as [`monitor_bounds_of`].
pub fn work_area_of(r: Rect) -> Option<Rect> {
    monitor_info_of(r).map(|(_, work)| work)
}

/// The monitor and work area bounds of [`monitor_bounds_of`] and [`work_area_of`].
fn monitor_info_of(r: Rect) -> Option<(Rect, Rect)> {
    let rc = RECT {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    };
    // SAFETY: `rc` is a valid RECT for the call's duration.
    let monitor = unsafe { MonitorFromRect(&rc, MONITOR_DEFAULTTONEAREST) };
    if monitor.is_invalid() {
        return None;
    }
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `monitor` came from Windows; `info` is a live local with its size set.
    if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        return None;
    }
    let rect = |m: RECT| Rect {
        left: m.left,
        top: m.top,
        right: m.right,
        bottom: m.bottom,
    };
    Some((rect(info.rcMonitor), rect(info.rcWork)))
}

fn monitors_uncached() -> Result<Layout, WinError> {
    let mut handles: Vec<HMONITOR> = Vec::new();
    // SAFETY: the callback only pushes to `handles`, which outlives the call.
    let listed = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(collect_monitor),
            LPARAM((&raw mut handles) as isize),
        )
    };
    if !listed.as_bool() {
        return Err(WinError::last("EnumDisplayMonitors"));
    }
    let hdr = hdr_by_device();
    let mut list = Vec::with_capacity(handles.len());
    for (index, h) in handles.into_iter().enumerate() {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        // SAFETY: `info` is a MONITORINFOEXW with cbSize set, which GetMonitorInfoW accepts
        // through a MONITORINFO pointer.
        if !unsafe { GetMonitorInfoW(h, (&raw mut info).cast::<MONITORINFO>()) }.as_bool() {
            return Err(WinError::last("GetMonitorInfoW"));
        }
        let (mut dpi_x, mut dpi_y) = (0u32, 0u32);
        // SAFETY: `h` came from EnumDisplayMonitors; both pointers are valid.
        unsafe { GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }
            .map_err(|e| WinError::from_win("GetDpiForMonitor", &e))?;
        let device = until_nul(&info.szDevice);
        let r = info.monitorInfo.rcMonitor;
        let fallback_id = u32::try_from(index + 1).unwrap_or(u32::MAX);
        list.push(Monitor {
            id: MonitorId(display_number(&device).unwrap_or(fallback_id)),
            bounds: Rect {
                left: r.left,
                top: r.top,
                right: r.right,
                bottom: r.bottom,
            },
            scale_percent: ((dpi_x * 100 + 48) / 96).clamp(100, 500),
            hdr: hdr
                .iter()
                .any(|(name, on)| *on && name.eq_ignore_ascii_case(&device)),
        });
    }
    layout_of(list)
}

/// The layout of the monitors Windows listed. One without an area, as Windows can report
/// while screens change, is left out so the others stay usable.
fn layout_of(mut list: Vec<Monitor>) -> Result<Layout, WinError> {
    list.retain(|m| !m.bounds.is_empty());
    Layout::new(list).map_err(|_| WinError::failed("monitors: Windows reported an invalid layout"))
}

unsafe extern "system" fn collect_monitor(h: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
    // SAFETY: `data` is the `&mut Vec<HMONITOR>` that `monitors` passed, alive during the
    // enumeration and used by nothing else meanwhile.
    let handles = unsafe { &mut *(data.0 as *mut Vec<HMONITOR>) };
    handles.push(h);
    BOOL(1)
}

/// `\\.\DISPLAY3` -> 3.
fn display_number(device: &str) -> Option<u32> {
    let digits = device.trim_start_matches(|c: char| !c.is_ascii_digit());
    digits.parse().ok()
}

/// Resolves `monitor` (a raw `HMONITOR` handle) to its hardware [`DisplayTargetKey`] so
/// DirectComposition per-target statistics can be matched to that specific display.
///
/// Results are cached against the display topology fingerprint and [`invalidate_monitors_cache`]
/// epoch so repeated lookups skip `QueryDisplayConfig`. Callers should also cache the returned
/// key per window and refresh only on monitor/display changes.
pub fn display_target_for_monitor(monitor: isize) -> Option<DisplayTargetKey> {
    if monitor == 0 {
        return None;
    }
    let hmon = HMONITOR(monitor as *mut std::ffi::c_void);
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: `hmon` is a monitor handle and `info` is a live `MONITORINFOEXW` with `cbSize` set.
    if !unsafe { GetMonitorInfoW(hmon, (&raw mut info).cast::<MONITORINFO>()) }.as_bool() {
        return None;
    }
    let device = until_nul(&info.szDevice);
    if device.is_empty() {
        return None;
    }
    let fp = monitor_fingerprint();
    {
        let cache = crate::lock(&DISPLAY_TARGETS_CACHE);
        if let Some(cached) = cache.as_ref()
            && cached.fingerprint == fp
        {
            return cached
                .targets
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(&device))
                .map(|(_, key)| *key);
        }
    }
    let targets = display_targets_by_device();
    let matched = targets
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(&device))
        .map(|(_, key)| *key);
    if !targets.is_empty() && MONITORS_EPOCH.load(Ordering::Acquire) == fp.epoch {
        let mut cache = crate::lock(&DISPLAY_TARGETS_CACHE);
        *cache = Some(CachedDisplayTargets {
            fingerprint: fp,
            targets,
        });
    }
    matched
}

/// For each active display path: its GDI device name and hardware [`DisplayTargetKey`].
fn display_targets_by_device() -> Vec<(String, DisplayTargetKey)> {
    let Some(paths) = active_paths() else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(paths.len());
    for p in &paths {
        let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                adapterId: p.sourceInfo.adapterId,
                id: p.sourceInfo.id,
            },
            ..Default::default()
        };
        // SAFETY: the header describes `source`, whose size it states.
        if unsafe { DisplayConfigGetDeviceInfo(&mut source.header) } != 0 {
            continue;
        }
        out.push((
            until_nul(&source.viewGdiDeviceName),
            DisplayTargetKey {
                adapter_low: p.targetInfo.adapterId.LowPart,
                adapter_high: p.targetInfo.adapterId.HighPart,
                vid_pn_source_id: p.sourceInfo.id,
                vid_pn_target_id: p.targetInfo.id,
            },
        ));
    }
    out
}

/// For each active display path: its GDI device name and whether HDR is on.
fn hdr_by_device() -> Vec<(String, bool)> {
    let Some(paths) = active_paths() else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(paths.len());
    for p in &paths {
        let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                adapterId: p.sourceInfo.adapterId,
                id: p.sourceInfo.id,
            },
            ..Default::default()
        };
        // SAFETY: the header describes `source`, whose size it states.
        if unsafe { DisplayConfigGetDeviceInfo(&mut source.header) } != 0 {
            continue;
        }
        let mut color = DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO,
                size: size_of::<DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO>() as u32,
                adapterId: p.targetInfo.adapterId,
                id: p.targetInfo.id,
            },
            ..Default::default()
        };
        // SAFETY: the header describes `color`, whose size it states.
        let hdr = unsafe { DisplayConfigGetDeviceInfo(&mut color.header) } == 0 && {
            // SAFETY: every bit pattern of the union is a valid u32.
            let bits = unsafe { color.Anonymous.value };
            // Bit 1 advancedColorEnabled, bit 2 wideColorEnforced: HDR is "enabled and not
            // merely wide colour".
            bits & 0b10 != 0 && bits & 0b100 == 0
        };
        out.push((until_nul(&source.viewGdiDeviceName), hdr));
    }
    out
}

fn active_paths() -> Option<Vec<DISPLAYCONFIG_PATH_INFO>> {
    for _ in 0..3 {
        let (mut n_paths, mut n_modes) = (0u32, 0u32);
        // SAFETY: both pointers are valid.
        let sized = unsafe {
            GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut n_paths, &mut n_modes)
        };
        if sized != ERROR_SUCCESS {
            return None;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); n_paths as usize];
        // SAFETY: an all-zero DISPLAYCONFIG_MODE_INFO is a valid value of this plain C struct.
        let mut modes =
            vec![unsafe { std::mem::zeroed::<DISPLAYCONFIG_MODE_INFO>() }; n_modes as usize];
        // SAFETY: the arrays hold the element counts passed with them.
        let got = unsafe {
            QueryDisplayConfig(
                QDC_ONLY_ACTIVE_PATHS,
                &mut n_paths,
                paths.as_mut_ptr(),
                &mut n_modes,
                modes.as_mut_ptr(),
                None,
            )
        };
        if got == ERROR_SUCCESS {
            paths.truncate(n_paths as usize);
            return Some(paths);
        }
        if got != ERROR_INSUFFICIENT_BUFFER {
            return None;
        }
        // The layout changed between the two calls; ask again.
    }
    None
}

/// False on the lock screen, the secure desktop (UAC, Ctrl+Alt+Del) and any other desktop
/// than the user's normal one.
pub fn desktop_is_interactive() -> bool {
    // SAFETY: plain call; the handle is closed below.
    let Ok(desk) =
        (unsafe { OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS) })
    else {
        return false;
    };
    let mut name = [0u16; 64];
    let mut needed = 0u32;
    // SAFETY: the buffer and its stated size match; `desk` is a valid desktop handle.
    let read = unsafe {
        GetUserObjectInformationW(
            HANDLE(desk.0),
            UOI_NAME,
            Some(name.as_mut_ptr().cast()),
            size_of_val(&name) as u32,
            Some(&mut needed),
        )
    };
    // SAFETY: `desk` came from OpenInputDesktop and is not used afterwards.
    let _ = unsafe { CloseDesktop(desk) };
    read.is_ok() && wide_eq_ignore_ascii_case(&name, b"Default")
}

/// Compares a NUL-terminated (or slice-bounded) UTF-16 buffer against an ASCII byte string
/// case-insensitively without heap allocation.
fn wide_eq_ignore_ascii_case(wide: &[u16], ascii: &[u8]) -> bool {
    let end = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
    let slice = &wide[..end];
    slice.len() == ascii.len()
        && slice
            .iter()
            .zip(ascii)
            .all(|(&w, &a)| u8::try_from(w).is_ok_and(|b| b.eq_ignore_ascii_case(&a)))
}

/// What `SHQueryUserNotificationState` reports, by the name of its `QUNS_*` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotificationState {
    /// `QUNS_NOT_PRESENT`: a screen saver runs, the machine is locked, or a non-active
    /// Fast User Switching session is in progress.
    NotPresent,
    /// `QUNS_BUSY`: a full-screen program runs (a borderless game, a browser in F11, a
    /// video player), or a presentation-mode program.
    Busy,
    /// `QUNS_RUNNING_D3D_FULL_SCREEN`: an exclusive full-screen Direct3D program runs.
    RunningD3dFullScreen,
    /// `QUNS_PRESENTATION_MODE`: presentation settings are on.
    PresentationMode,
    /// `QUNS_ACCEPTS_NOTIFICATIONS`: none of the others.
    AcceptsNotifications,
    /// `QUNS_QUIET_TIME`: the first hour after a new user's first sign-in.
    QuietTime,
    /// `QUNS_APP`: a Windows Store app is in front.
    App,
    /// A value this build does not know.
    Other(i32),
    /// The call failed.
    Unreadable,
}

impl NotificationState {
    fn from_quns(state: QUERY_USER_NOTIFICATION_STATE) -> NotificationState {
        match state {
            QUNS_NOT_PRESENT => NotificationState::NotPresent,
            QUNS_BUSY => NotificationState::Busy,
            QUNS_RUNNING_D3D_FULL_SCREEN => NotificationState::RunningD3dFullScreen,
            QUNS_PRESENTATION_MODE => NotificationState::PresentationMode,
            QUNS_ACCEPTS_NOTIFICATIONS => NotificationState::AcceptsNotifications,
            QUNS_QUIET_TIME => NotificationState::QuietTime,
            QUNS_APP => NotificationState::App,
            QUERY_USER_NOTIFICATION_STATE(n) => NotificationState::Other(n),
        }
    }
}

impl std::fmt::Display for NotificationState {
    /// The `QUNS_*` name, for the log.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = match self {
            NotificationState::NotPresent => "QUNS_NOT_PRESENT",
            NotificationState::Busy => "QUNS_BUSY",
            NotificationState::RunningD3dFullScreen => "QUNS_RUNNING_D3D_FULL_SCREEN",
            NotificationState::PresentationMode => "QUNS_PRESENTATION_MODE",
            NotificationState::AcceptsNotifications => "QUNS_ACCEPTS_NOTIFICATIONS",
            NotificationState::QuietTime => "QUNS_QUIET_TIME",
            NotificationState::App => "QUNS_APP",
            NotificationState::Other(n) => return write!(f, "QUNS({n})"),
            NotificationState::Unreadable => "unreadable",
        };
        f.write_str(name)
    }
}

/// Whether a full-screen program is in front, from what Windows reports: an exclusive
/// full-screen Direct3D program or a `QUNS_BUSY` window covering its whole monitor, ONLY
/// when a verified non-zero foreground window exists (`has_foreground`). An unverifiable
/// `(0, true)` check does not bind a full-screen session.
fn full_screen_from_state(
    state: NotificationState,
    covers_monitor: bool,
    has_foreground: bool,
) -> bool {
    if !has_foreground {
        return false;
    }
    match state {
        NotificationState::RunningD3dFullScreen => true,
        NotificationState::Busy => covers_monitor,
        _ => false,
    }
}

/// Fast check returning the exact verified non-zero foreground HWND when a full-screen
/// program is currently in front, or `None` otherwise.
///
/// The verdict and the HWND travel together so callers bind exactly the window that passed
/// the check rather than reading `GetForegroundWindow()` separately. Checks
/// `SHQueryUserNotificationState` first and only queries the foreground window and its
/// monitor when Windows reports `QUNS_RUNNING_D3D_FULL_SCREEN` or `QUNS_BUSY`, skipping
/// `GetCursorInfo` and `GetClipCursor`.
pub fn full_screen_app_hwnd() -> Option<isize> {
    // SAFETY: plain call; the state is returned by value.
    let state = match unsafe { SHQueryUserNotificationState() } {
        Ok(s) => NotificationState::from_quns(s),
        Err(_) => return None,
    };
    match state {
        NotificationState::RunningD3dFullScreen => {
            // SAFETY: plain query; require a verified non-zero foreground HWND.
            let fg = unsafe { GetForegroundWindow() };
            (!fg.is_invalid()).then_some(fg.0 as isize)
        }
        NotificationState::Busy => {
            let (fg, _, covered) = foreground_window_monitor_and_cover();
            (covered && !fg.is_invalid() && !is_shell_surface_over_monitor(state, fg))
                .then_some(fg.0 as isize)
        }
        _ => None,
    }
}

/// True when `QUNS_BUSY` comes from one of the shell's own surfaces in front: the newer
/// Search panel of `ShellHost.exe` is a borderless window over its whole monitor, which
/// Windows reports as a full-screen program. It is no program the overlay must stay out of
/// the way of: the overlay opens focused over it, as over Start, and its zones stay. Only
/// asked once the foreground covers its monitor (one cached process lookup).
fn is_shell_surface_over_monitor(state: NotificationState, foreground: HWND) -> bool {
    state == NotificationState::Busy
        && !foreground.is_invalid()
        && crate::shell_surface_of(foreground.0 as isize).is_some()
}

/// Fast check for whether a full-screen program is currently in front.
///
/// Delegates to [`full_screen_app_hwnd`]; callers that bind or target the foreground window
/// should call [`full_screen_app_hwnd`] directly so the verdict and verified HWND stay coupled.
pub fn is_full_screen_app() -> bool {
    full_screen_app_hwnd().is_some()
}

fn foreground_window_monitor_and_cover() -> (HWND, Option<Rect>, bool) {
    // SAFETY: plain call.
    let foreground = unsafe { GetForegroundWindow() };
    if foreground.is_invalid() {
        return (foreground, None, false);
    }
    let monitor = monitor_of(foreground);
    let window = crate::frame::window_rect(foreground);
    let covered = matches!((window, monitor), (Some(w), Some(m)) if covers(w, m));
    (foreground, monitor, covered)
}

/// Whether `window` covers all of `monitor` (it may reach past it).
fn covers(window: Rect, monitor: Rect) -> bool {
    window.left <= monitor.left
        && window.top <= monitor.top
        && window.right >= monitor.right
        && window.bottom >= monitor.bottom
}

/// What [`full_screen_game_monitor`] read, kept for the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FullScreenCheck {
    /// What `SHQueryUserNotificationState` reported.
    pub state: NotificationState,
    /// The foreground window covers its whole monitor.
    pub covers_monitor: bool,
    /// The pointer is hidden (`GetCursorInfo` flags without `CURSOR_SHOWING`).
    pub pointer_hidden: bool,
    /// The pointer is confined by `GetClipCursor` to a small box inside the monitor.
    pub pointer_clipped: bool,
    /// The foreground window belongs to a known non-game desktop app (browser, editor,
    /// terminal, presentation app, or Explorer shell) so `QUNS_BUSY` full-screen mode (such
    /// as F11 in Edge/Chrome) is not mistaken for a full-screen game.
    pub non_game_app: bool,
    /// The bounds of the monitor holding the foreground window (the nearest one), physical
    /// pixels; `None` without a foreground window or when it cannot be read.
    pub monitor: Option<Rect>,
    /// The foreground window read for this check, as the zones' window id (its handle);
    /// `None` without one. The overlay keeps zones off this exact window when it opens over
    /// a full-screen game, without looking the foreground up again.
    pub foreground: Option<u64>,
}

impl FullScreenCheck {
    /// Verified non-zero foreground HWND read for this check, or `None` when null/unavailable.
    pub fn verified_foreground(&self) -> Option<isize> {
        self.foreground.map(|h| h as isize).filter(|&h| h != 0)
    }

    /// Exact verified non-zero foreground HWND when a full-screen program is in front, or
    /// `None` otherwise. Keeps the verdict and the verified HWND coupled.
    pub fn verified_full_screen_app(&self) -> Option<isize> {
        self.is_full_screen_app()
            .then(|| self.verified_foreground())
            .flatten()
    }

    /// Exact verified non-zero foreground HWND when a full-screen game is in front, or
    /// `None` otherwise. Keeps the verdict and the verified HWND coupled.
    pub fn verified_full_screen_game(&self) -> Option<isize> {
        self.is_full_screen_game()
            .then(|| self.verified_foreground())
            .flatten()
    }

    /// Whether a full-screen program with a verified non-zero foreground window is in front
    /// (the rule is on [`full_screen_game_monitor`]). The overlay then opens without taking
    /// the focus, so the program is not minimised.
    pub fn is_full_screen_app(&self) -> bool {
        full_screen_from_state(
            self.state,
            self.covers_monitor,
            self.verified_foreground().is_some(),
        )
    }

    /// Whether a full-screen game with a verified non-zero foreground window is in front
    /// (consistent across FPS gameplay, game menus / lobbies, and RTS / MOBA games with a
    /// visible cursor):
    /// - `QUNS_RUNNING_D3D_FULL_SCREEN` is a Direct3D full-screen game when a verified
    ///   foreground HWND exists;
    /// - `QUNS_BUSY` covering its monitor is a full-screen game unless the foreground
    ///   process is a known browser, editor, terminal, presentation app, or Explorer shell.
    pub fn is_full_screen_game(&self) -> bool {
        if self.verified_foreground().is_none() {
            return false;
        }
        match self.state {
            NotificationState::RunningD3dFullScreen => true,
            NotificationState::Busy => self.covers_monitor && !self.non_game_app,
            _ => false,
        }
    }

    /// Whether the pointer is held by the foreground app: either hidden or clipped to a
    /// tight box inside its monitor.
    pub fn pointer_locked(&self) -> bool {
        self.pointer_hidden || self.pointer_clipped
    }

    /// Whether a full-screen game holds the pointer: a full-screen program is in front and
    /// the pointer is hidden, so nothing could be selected on an overlay.
    pub fn is_game(&self) -> bool {
        self.is_full_screen_app() && self.pointer_hidden
    }

    /// The bounds of the game's monitor when [`FullScreenCheck::is_game`], else `None`: it
    /// is captured at once, with no overlay.
    pub fn game_monitor(&self) -> Option<Rect> {
        self.monitor.filter(|_| self.is_game())
    }
}

/// Whether a cursor-clip rectangle traps the pointer inside `monitor` (a 1x1 center pin
/// or a small FPS clip box), rather than confining it to the whole monitor, the virtual
/// desktop, or an empty rectangle.
fn clip_traps_pointer(clip: Rect, monitor: Rect) -> bool {
    clip.width() > 0
        && clip.height() > 0
        && clip.width() < monitor.width() / 2
        && clip.height() < monitor.height() / 2
}

/// Whether `GetClipCursor` currently pins the pointer to a tight box inside `monitor`.
/// False when there is no monitor or `GetClipCursor` fails.
fn pointer_clipped(monitor: Option<Rect>) -> bool {
    let Some(monitor) = monitor else {
        return false;
    };
    let mut rect = RECT::default();
    // SAFETY: `rect` is a valid, live `RECT` out-parameter for `GetClipCursor`.
    if unsafe { GetClipCursor(&mut rect) }.is_err() {
        return false;
    }
    let clip = Rect {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    };
    clip_traps_pointer(clip, monitor)
}

/// Whether a full-screen program is in front, whether it holds the pointer, and on which
/// monitor. A full-screen program is in front when `SHQueryUserNotificationState` reports
/// `QUNS_RUNNING_D3D_FULL_SCREEN`, or reports `QUNS_BUSY` while the foreground window covers
/// its whole monitor ([`FullScreenCheck::is_full_screen_app`]); it is a game holding the
/// pointer when the pointer is hidden as well ([`FullScreenCheck::game_monitor`] gives its
/// monitor). The fields say what was read, for the log. Only reads: no window, focus or setting changes. Needs
/// [`set_dpi_awareness`] first, or Windows reports scaled coordinates.
pub fn full_screen_game_monitor() -> FullScreenCheck {
    // SAFETY: plain call; the state is returned by value.
    let state = match unsafe { SHQueryUserNotificationState() } {
        Ok(s) => NotificationState::from_quns(s),
        Err(_) => NotificationState::Unreadable,
    };
    let (foreground, monitor, covers_monitor) = foreground_window_monitor_and_cover();
    let covers_monitor = covers_monitor && !is_shell_surface_over_monitor(state, foreground);
    // Only query the foreground process image when `QUNS_BUSY` covers its monitor: for
    // normal desktop windows or `QUNS_RUNNING_D3D_FULL_SCREEN`, `is_full_screen_game()`
    // ignores `non_game_app`, so skipping `OpenProcess` + `QueryFullProcessImageNameW`
    // avoids two kernel calls on every regular desktop capture.
    let non_game_app = state == NotificationState::Busy
        && covers_monitor
        && !foreground.is_invalid()
        && is_known_non_game_window(foreground);
    FullScreenCheck {
        state,
        covers_monitor,
        pointer_hidden: pointer_hidden(),
        pointer_clipped: pointer_clipped(monitor),
        non_game_app,
        monitor,
        foreground: (!foreground.is_invalid()).then_some(foreground.0 as usize as u64),
    }
}

/// Lowercase executable basenames of desktop apps that commonly enter `QUNS_BUSY`
/// full-screen (F11 browsers, slide decks, editors, terminals, the shell, video players,
/// calls, document viewers) where users pressing the record shortcut still expect the
/// region-selection overlay, and the saved-clip card after a recording.
const NON_GAME_EXES: &[&str] = &[
    "msedge.exe",
    "chrome.exe",
    "firefox.exe",
    "brave.exe",
    "opera.exe",
    "vivaldi.exe",
    "arc.exe",
    "zen.exe",
    "waterfox.exe",
    "librewolf.exe",
    "floorp.exe",
    "chromium.exe",
    "thorium.exe",
    "powerpnt.exe",
    "code.exe",
    "zed.exe",
    "windowsterminal.exe",
    "explorer.exe",
    "devenv.exe",
    "idea64.exe",
    "notepad++.exe",
    "notepad.exe",
    "winword.exe",
    "excel.exe",
    // Terminal and script hosts (a full-screen WinForms or WPF window from a script).
    "pwsh.exe",
    "powershell.exe",
    "cmd.exe",
    // Video and media players.
    "vlc.exe",
    "mpv.exe",
    "mpc-hc64.exe",
    "mpc-be64.exe",
    "potplayermini64.exe",
    "wmplayer.exe",
    "microsoft.media.player.exe",
    "kodi.exe",
    "plex.exe",
    "spotify.exe",
    // Calls, chat and streaming tools.
    "ms-teams.exe",
    "teams.exe",
    "zoom.exe",
    "discord.exe",
    "slack.exe",
    "obs64.exe",
    // Document and picture viewers.
    "acrobat.exe",
    "acrord32.exe",
    "sumatrapdf.exe",
    "photos.exe",
];

/// True when `image_path` (UTF-16) has an executable basename matching [`NON_GAME_EXES`]
/// (ASCII case-insensitive), with zero heap allocation.
fn is_non_game_exe_utf16(image_path: &[u16]) -> bool {
    let base = match image_path
        .iter()
        .rposition(|&u| u == u16::from(b'\\') || u == u16::from(b'/'))
    {
        Some(pos) => &image_path[pos + 1..],
        None => image_path,
    };
    NON_GAME_EXES.iter().any(|&exe| {
        let bytes = exe.as_bytes();
        base.len() == bytes.len()
            && base
                .iter()
                .zip(bytes)
                .all(|(&u, &b)| u <= 0x7F && (u as u8).eq_ignore_ascii_case(&b))
    })
}

/// True when `image_path`'s executable basename matches [`NON_GAME_EXES`] (ASCII
/// case-insensitive).
#[cfg(test)]
fn is_non_game_exe(image_path: &str) -> bool {
    let base = image_path.rsplit(['\\', '/']).next().unwrap_or(image_path);
    NON_GAME_EXES
        .iter()
        .any(|&exe| base.eq_ignore_ascii_case(exe))
}

/// True when `hwnd`'s process image is a known non-game desktop app. If the process cannot
/// be queried (for example, a kernel anti-cheat-protected game stripping
/// `PROCESS_QUERY_LIMITED_INFORMATION`), returns `false` so the game is still recognised.
fn is_known_non_game_window(hwnd: HWND) -> bool {
    let mut pid = 0u32;
    // SAFETY: `pid` is a valid out pointer; `hwnd` was checked valid by the caller.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid == 0 {
        return false;
    }
    // SAFETY: plain query; handle is closed before returning.
    let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
    else {
        return false;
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
        return false;
    }
    buf.get(..len as usize).is_some_and(is_non_game_exe_utf16)
}

/// Whether the pointer is hidden the way a game hides it: `GetCursorInfo`'s flags are neither
/// `CURSOR_SHOWING` nor `CURSOR_SUPPRESSED`. A suppressed pointer (the last input came from
/// touch or a pen) comes back with the next mouse move, so it is not hidden. False when it
/// cannot be read.
fn pointer_hidden() -> bool {
    let mut info = CURSORINFO {
        cbSize: size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `info` is a CURSORINFO with cbSize set, as the call requires.
    unsafe { GetCursorInfo(&mut info) }.is_ok() && hidden_flags(info.flags.0)
}

/// The decision of [`pointer_hidden`] on `GetCursorInfo`'s flags.
fn hidden_flags(flags: u32) -> bool {
    flags & (CURSOR_SHOWING.0 | CURSOR_SUPPRESSED.0) == 0
}

/// The bounds of the monitor holding `window` (the nearest one), physical pixels.
fn monitor_of(window: HWND) -> Option<Rect> {
    // SAFETY: an invalid or vanished window handle makes MonitorFromWindow fall back to the
    // nearest monitor or return null, which is checked.
    let monitor = unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST) };
    if monitor.is_invalid() {
        return None;
    }
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `info` is a MONITORINFO with cbSize set; `monitor` came from Windows.
    if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        return None;
    }
    let r = info.rcMonitor;
    Some(Rect {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    })
}

/// Brings `hwnd` to the foreground and gives it the keyboard focus, by attaching to the
/// input of the current foreground window's thread for the moment (the method that passed
/// on 2026-11-07). Call it on the thread that owns `hwnd`. True when `hwnd` is the
/// foreground window afterwards.
pub fn take_foreground(hwnd: isize) -> bool {
    try_foreground(hwnd).ours
}

/// How a [`try_foreground`] went, step by step, for the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForegroundTry {
    /// The foreground window's thread was another, so its input was attached.
    pub attach_tried: bool,
    /// That attachment succeeded.
    pub attached: bool,
    /// `SetForegroundWindow` reported success.
    pub set: bool,
    /// `hwnd` is the foreground window afterwards.
    pub ours: bool,
}

/// [`take_foreground`], telling which step held where it failed.
pub fn try_foreground(hwnd: isize) -> ForegroundTry {
    let target = HWND(hwnd as *mut _);
    // SAFETY: plain calls; an invalid window handle makes them fail, not misbehave. The
    // input attachment is undone before returning.
    unsafe {
        let foreground = GetForegroundWindow();
        if foreground == target {
            if GetFocus() != target {
                let _ = SetFocus(Some(target));
            }
            return ForegroundTry {
                attach_tried: false,
                attached: false,
                set: true,
                ours: true,
            };
        }
        let their_thread = GetWindowThreadProcessId(foreground, None);
        let our_thread = GetCurrentThreadId();
        let attach_tried = their_thread != 0 && their_thread != our_thread;
        let attached = attach_tried && AttachThreadInput(our_thread, their_thread, true).as_bool();
        let set = SetForegroundWindow(target).as_bool();
        let _ = SetFocus(Some(target));
        if attached {
            let _ = AttachThreadInput(our_thread, their_thread, false);
        }
        ForegroundTry {
            attach_tried,
            attached,
            set,
            ours: GetForegroundWindow() == target,
        }
    }
}

/// Owns the cancellation epoch for foreground switches queued on the helper thread
/// ([`take_foreground_on_helper`]). Calling [`ForegroundGate::cancel`] invalidates every
/// token previously issued so queued jobs and in-flight backoff retries abort before
/// attaching to any thread or changing the foreground window.
#[derive(Debug, Default)]
pub struct ForegroundGate {
    epoch: Arc<AtomicU64>,
}

impl ForegroundGate {
    /// A new cancellation gate with no active jobs.
    pub fn new() -> Self {
        Self::default()
    }

    /// Invalidates every previously issued [`ForegroundToken`].
    pub fn cancel(&self) -> u64 {
        self.epoch.fetch_add(1, Ordering::SeqCst).wrapping_add(1)
    }

    /// Invalidates previous tokens and issues a fresh live token for a new helper request.
    pub fn next_token(&self) -> ForegroundToken {
        let expected = self.cancel();
        ForegroundToken {
            epoch: Arc::clone(&self.epoch),
            expected,
        }
    }
}

/// Live-session token checked by the foreground helper thread before every attempt and after
/// every wait, before calling `AttachThreadInput` or `SetForegroundWindow`.
#[derive(Clone, Debug)]
pub struct ForegroundToken {
    epoch: Arc<AtomicU64>,
    expected: u64,
}

impl ForegroundToken {
    /// True while this token has not been cancelled or superseded by a newer request.
    pub fn is_live(&self) -> bool {
        self.epoch.load(Ordering::SeqCst) == self.expected
    }
}

/// Shared per-session revocation flag passed to every helper worker job (take and restore)
/// for a session. Any foreign foreground observation on either the UI thread or a worker
/// thread calls [`RestoreRevoke::revoke`], permanently preventing any queued or subsequent
/// restore (including one carrying `allow_none_until`) from executing for that session.
#[derive(Clone, Debug, Default)]
pub struct RestoreRevoke {
    revoked: Arc<AtomicBool>,
}

impl RestoreRevoke {
    /// Creates a fresh unrevoked handle for a new session.
    pub fn new() -> Self {
        Self::default()
    }

    /// Resets this handle for a new session, reusing its `Arc` allocation when no prior
    /// worker still holds a clone (`Arc::get_mut`), and allocating a fresh handle only if an
    /// earlier session's worker is still in flight.
    pub fn reset_for_new_session(&mut self) {
        if let Some(flag) = Arc::get_mut(&mut self.revoked) {
            *flag.get_mut() = false;
        } else {
            self.revoked = Arc::new(AtomicBool::new(false));
        }
    }

    /// Permanently revokes restore permission for this session.
    pub fn revoke(&self) {
        self.revoked.store(true, Ordering::SeqCst);
    }

    /// True once any foreign observation (on the UI thread or any helper worker) has revoked
    /// restore permission for this session.
    pub fn is_revoked(&self) -> bool {
        self.revoked.load(Ordering::SeqCst)
    }

    /// True when `self` and `other` share the same underlying revocation allocation.
    #[cfg(any(test, feature = "test-support"))]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.revoked, &other.revoked)
    }

    /// Underlying allocation address for test-only reuse assertions without retaining a clone.
    #[cfg(any(test, feature = "test-support"))]
    pub fn ptr_addr(&self) -> usize {
        Arc::as_ptr(&self.revoked) as usize
    }
}

/// Inline bounded log of foreground HWNDs observed by a helper worker (zero heap
/// allocations). Consecutive duplicates are collapsed while preserving transition order
/// (e.g. `[GAME, OTHER, GAME]` or `[GAME, 0, GAME]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ObservedHwnds {
    entries: [isize; Self::CAP],
    len: u8,
}

impl ObservedHwnds {
    /// Maximum distinct consecutive foreground transitions stored inline.
    pub const CAP: usize = 16;

    /// Empty observation log.
    pub const fn new() -> Self {
        Self {
            entries: [0; Self::CAP],
            len: 0,
        }
    }

    /// Appends `hwnd` if it differs from the previous recorded entry.
    pub fn push_dedup(&mut self, hwnd: isize) {
        let len = self.len as usize;
        if len > 0 && self.entries[len - 1] == hwnd {
            return;
        }
        if len < Self::CAP {
            self.entries[len] = hwnd;
            self.len += 1;
        }
    }

    /// Appends a decisive foreign HWND even if the inline buffer reached capacity, replacing
    /// the final slot so a foreign observation is never dropped.
    pub fn push_foreign(&mut self, hwnd: isize) {
        let len = self.len as usize;
        if len > 0 && self.entries[len - 1] == hwnd {
            return;
        }
        if len < Self::CAP {
            self.entries[len] = hwnd;
            self.len += 1;
        } else {
            self.entries[Self::CAP - 1] = hwnd;
        }
    }

    /// Recorded HWNDs as a borrowed slice.
    pub fn as_slice(&self) -> &[isize] {
        &self.entries[..self.len as usize]
    }

    /// Builds an [`ObservedHwnds`] from a slice (keeping up to [`Self::CAP`] entries).
    pub fn from_slice(slice: &[isize]) -> Self {
        let mut out = Self::new();
        for &h in slice.iter().take(Self::CAP) {
            out.entries[out.len as usize] = h;
            out.len += 1;
        }
        out
    }
}

impl std::ops::Deref for ObservedHwnds {
    type Target = [isize];

    fn deref(&self) -> &[isize] {
        self.as_slice()
    }
}

impl AsRef<[isize]> for ObservedHwnds {
    fn as_ref(&self) -> &[isize] {
        self.as_slice()
    }
}

impl<'a> IntoIterator for &'a ObservedHwnds {
    type Item = &'a isize;
    type IntoIter = std::slice::Iter<'a, isize>;

    fn into_iter(self) -> Self::IntoIter {
        self.as_slice().iter()
    }
}

impl<const N: usize> From<[isize; N]> for ObservedHwnds {
    fn from(values: [isize; N]) -> Self {
        Self::from_slice(&values)
    }
}

impl From<&[isize]> for ObservedHwnds {
    fn from(values: &[isize]) -> Self {
        Self::from_slice(values)
    }
}

impl From<Vec<isize>> for ObservedHwnds {
    fn from(values: Vec<isize>) -> Self {
        Self::from_slice(&values)
    }
}

impl PartialEq<[isize]> for ObservedHwnds {
    fn eq(&self, other: &[isize]) -> bool {
        self.as_slice() == other
    }
}

impl<const N: usize> PartialEq<[isize; N]> for ObservedHwnds {
    fn eq(&self, other: &[isize; N]) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl PartialEq<Vec<isize>> for ObservedHwnds {
    fn eq(&self, other: &Vec<isize>) -> bool {
        self.as_slice() == other.as_slice()
    }
}

/// Outcome recorded by the foreground helper worker for a [`ForegroundRequest`], carrying
/// every foreground HWND observed during the job so the UI thread has a single source of
/// truth for what happened to the foreground (including switches during backoff, attach,
/// or settle).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForegroundReply {
    /// Whether `SetForegroundWindow` reported success (or target was already in front)
    /// without observing a foreign foreground switch.
    pub set: bool,
    /// Every foreground HWND observed by the helper worker during this job (consecutive
    /// duplicates collapsed while preserving transition order, e.g. `[GAME, OTHER, GAME]`
    /// or `[GAME, 0, GAME]`). Stored inline with zero heap allocations.
    pub observed: ObservedHwnds,
    /// Decisive foreground HWND observed by the helper (preserving the first foreign window
    /// observed if any, otherwise the last observed HWND; `0` when none).
    pub observed_foreground: isize,
}

/// Reply slot attached to a [`ForegroundRequest`] so the helper thread publishes
/// [`ForegroundReply`] (including every observed HWND) before posting the completion
/// message back to the UI window. Polling an unfinished slot is a single atomic load;
/// dispatch consumes the reply via [`Self::take`] and reuses the slot via [`Self::try_reset`].
#[derive(Clone, Debug, Default)]
pub struct ForegroundReplySlot {
    inner: Arc<(AtomicBool, Mutex<Option<ForegroundReply>>)>,
}

impl ForegroundReplySlot {
    /// Creates an empty reply slot.
    pub fn new() -> Self {
        Self::default()
    }

    /// True once the helper worker has published its final [`ForegroundReply`] (single
    /// acquire atomic load, no lock).
    pub fn is_ready(&self) -> bool {
        self.inner.0.load(Ordering::Acquire)
    }

    /// Publishes `reply` with release semantics before notifying the UI thread.
    pub fn store(&self, reply: ForegroundReply) {
        *crate::lock(&self.inner.1) = Some(reply);
        self.inner.0.store(true, Ordering::Release);
    }

    /// Borrows the published [`ForegroundReply`] under the lock without cloning, or returns
    /// `None` if nothing has been published yet.
    pub fn inspect<R>(&self, f: impl FnOnce(&ForegroundReply) -> R) -> Option<R> {
        if !self.inner.0.load(Ordering::Acquire) {
            return None;
        }
        let guard = crate::lock(&self.inner.1);
        guard.as_ref().map(f)
    }

    /// Consumes and returns the published [`ForegroundReply`] on dispatch, clearing the slot
    /// so it can be recycled by a subsequent helper request.
    pub fn take(&self) -> Option<ForegroundReply> {
        if !self.inner.0.load(Ordering::Acquire) {
            return None;
        }
        let reply = crate::lock(&self.inner.1).take();
        self.inner.0.store(false, Ordering::Release);
        reply
    }

    /// Reads the published [`ForegroundReply`] without consuming it, or `None` if nothing has
    /// been stored yet.
    pub fn load(&self) -> Option<ForegroundReply> {
        if !self.inner.0.load(Ordering::Acquire) {
            return None;
        }
        *crate::lock(&self.inner.1)
    }

    /// Resets this slot in place when no helper worker still holds a clone (`Arc::get_mut`),
    /// avoiding a heap allocation on the next helper request. Returns `true` if reused.
    pub fn try_reset(&mut self) -> bool {
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            *inner.0.get_mut() = false;
            *inner.1.get_mut().unwrap_or_else(|e| e.into_inner()) = None;
            true
        } else {
            false
        }
    }

    /// True when `self` and `other` share the same underlying slot allocation.
    #[cfg(any(test, feature = "test-support"))]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    /// Underlying allocation address for test-only reuse assertions without retaining a clone.
    #[cfg(any(test, feature = "test-support"))]
    pub fn ptr_addr(&self) -> usize {
        Arc::as_ptr(&self.inner) as usize
    }
}

/// Outcome recorded by the restore helper worker for a [`RestoreForegroundRequest`],
/// carrying every foreground HWND observed so the UI thread permanently revokes restore
/// permission on any foreign observation instead of retrying at hide time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RestoreReply {
    /// Whether foreground reached (or was already on) `req.target`.
    pub restored: bool,
    /// Every foreground HWND observed by the restore worker during this job (inline, zero
    /// heap allocations).
    pub observed: ObservedHwnds,
}

/// Reply slot attached to a [`RestoreForegroundRequest`] so the restore helper publishes
/// [`RestoreReply`] before posting its completion message. Polling an unfinished slot is
/// a single atomic load; dispatch consumes via [`Self::take`] and reuses via [`Self::try_reset`].
#[derive(Clone, Debug, Default)]
pub struct RestoreReplySlot {
    inner: Arc<(AtomicBool, Mutex<Option<RestoreReply>>)>,
}

impl RestoreReplySlot {
    /// Creates an empty restore reply slot.
    pub fn new() -> Self {
        Self::default()
    }

    /// True once the restore worker has published its final [`RestoreReply`].
    pub fn is_ready(&self) -> bool {
        self.inner.0.load(Ordering::Acquire)
    }

    /// Publishes `reply` with release semantics before notifying the UI thread.
    pub fn store(&self, reply: RestoreReply) {
        *crate::lock(&self.inner.1) = Some(reply);
        self.inner.0.store(true, Ordering::Release);
    }

    /// Borrows the published [`RestoreReply`] under the lock without cloning, or returns
    /// `None` if nothing has been published yet.
    pub fn inspect<R>(&self, f: impl FnOnce(&RestoreReply) -> R) -> Option<R> {
        if !self.inner.0.load(Ordering::Acquire) {
            return None;
        }
        let guard = crate::lock(&self.inner.1);
        guard.as_ref().map(f)
    }

    /// Consumes and returns the published [`RestoreReply`] on dispatch.
    pub fn take(&self) -> Option<RestoreReply> {
        if !self.inner.0.load(Ordering::Acquire) {
            return None;
        }
        let reply = crate::lock(&self.inner.1).take();
        self.inner.0.store(false, Ordering::Release);
        reply
    }

    /// Reads the published [`RestoreReply`] without consuming it, or `None` if nothing has
    /// been stored yet.
    pub fn load(&self) -> Option<RestoreReply> {
        if !self.inner.0.load(Ordering::Acquire) {
            return None;
        }
        *crate::lock(&self.inner.1)
    }

    /// Resets this slot in place when no restore worker still holds a clone (`Arc::get_mut`),
    /// avoiding a heap allocation on the next restore request. Returns `true` if reused.
    pub fn try_reset(&mut self) -> bool {
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            *inner.0.get_mut() = false;
            *inner.1.get_mut().unwrap_or_else(|e| e.into_inner()) = None;
            true
        } else {
            false
        }
    }

    /// True when `self` and `other` share the same underlying slot allocation.
    #[cfg(any(test, feature = "test-support"))]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    /// Underlying allocation address for test-only reuse assertions without retaining a clone.
    #[cfg(any(test, feature = "test-support"))]
    pub fn ptr_addr(&self) -> usize {
        Arc::as_ptr(&self.inner) as usize
    }
}

/// Arguments for a foreground switch executed off the UI thread
/// ([`take_foreground_on_helper`]).
#[derive(Clone, Debug)]
pub struct ForegroundRequest {
    /// Target window to bring to the foreground.
    pub hwnd: isize,
    /// Message posted back to `hwnd` once the attempt finishes.
    pub msg: u32,
    /// Generation identifier delivered in `wparam`.
    pub wparam: usize,
    /// Original foreground window observed before the switch; if another window takes the
    /// foreground before or between attempts, the helper aborts without stealing focus.
    pub expected_foreground: isize,
    /// Live-session token; once cancelled, queued and retrying attempts abort before
    /// attaching or switching foreground.
    pub token: ForegroundToken,
    /// Shared reply slot populated by the helper before posting `msg` so the UI thread learns
    /// every foreground HWND observed during the job (including switches during backoff).
    pub reply: ForegroundReplySlot,
    /// Optional per-session permanent restore revocation flag tripped if the helper observes
    /// a foreign foreground window (`None` on ordinary desktop or editor jobs to avoid
    /// unnecessary allocations).
    pub restore_revoke: Option<RestoreRevoke>,
    /// True for sessions bound to a verified full-screen game (overlay game Show/Promote or
    /// editor over a full-screen game): runs the fail-closed pre-check, backoff, settle, and
    /// observation-logging path. False for ordinary desktop opens, which run the lightweight
    /// single-shot 20f6f5e switch off the UI thread with no backoff, settle sleep, or reply
    /// locking.
    pub over_game: bool,
}

const HELPER_RETRY_WAIT: std::time::Duration = std::time::Duration::from_millis(8);
const HELPER_RETRY_SLICE: std::time::Duration = std::time::Duration::from_millis(2);
const HELPER_SETTLE_WAIT: std::time::Duration = std::time::Duration::from_millis(12);

/// Outcome of one foreground helper job execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HelperOutcome {
    /// Whether `SetForegroundWindow` reported success (or the target was already in front).
    set: bool,
    /// Whether to post the completion message back to `req.hwnd`.
    post: bool,
    /// Foreground HWND observed at the decisive check (preserving any foreign HWND seen during
    /// pre-check, backoff, attach, or settle).
    observed_foreground: isize,
}

trait ForegroundOps {
    fn get_foreground(&mut self) -> isize;
    fn is_window_visible(&mut self, hwnd: isize) -> bool;
    fn window_thread(&mut self, hwnd: isize) -> u32;
    fn current_thread(&self) -> u32;
    fn attach_thread_input(&mut self, from: u32, to: u32, attach: bool) -> bool;
    fn set_foreground(&mut self, hwnd: isize) -> bool;
    fn sleep(&mut self, d: std::time::Duration);
}

struct Win32ForegroundOps;

impl ForegroundOps for Win32ForegroundOps {
    fn get_foreground(&mut self) -> isize {
        // SAFETY: plain Win32 query.
        unsafe { GetForegroundWindow().0 as isize }
    }

    fn is_window_visible(&mut self, hwnd: isize) -> bool {
        let target = HWND(hwnd as *mut _);
        // SAFETY: plain Win32 queries; an invalid handle returns false harmlessly.
        unsafe { IsWindow(Some(target)).as_bool() && IsWindowVisible(target).as_bool() }
    }

    fn window_thread(&mut self, hwnd: isize) -> u32 {
        // SAFETY: plain Win32 query; an invalid handle returns 0.
        unsafe { GetWindowThreadProcessId(HWND(hwnd as *mut _), None) }
    }

    fn current_thread(&self) -> u32 {
        // SAFETY: plain Win32 query.
        unsafe { GetCurrentThreadId() }
    }

    fn attach_thread_input(&mut self, from: u32, to: u32, attach: bool) -> bool {
        // SAFETY: plain Win32 call; detached immediately after `SetForegroundWindow`.
        unsafe { AttachThreadInput(from, to, attach).as_bool() }
    }

    fn set_foreground(&mut self, hwnd: isize) -> bool {
        // SAFETY: plain Win32 call; invalid handle fails harmlessly.
        unsafe { SetForegroundWindow(HWND(hwnd as *mut _)).as_bool() }
    }

    fn sleep(&mut self, d: std::time::Duration) {
        std::thread::sleep(d);
    }
}

enum PreCheck {
    AlreadyOurs(isize),
    Ready(isize),
    Abort { observed: Option<isize> },
}

fn is_foreign_to_request(req: &ForegroundRequest, fg: isize) -> bool {
    fg != 0 && fg != req.hwnd && fg != req.expected_foreground
}

fn check_before_attach(req: &ForegroundRequest, ops: &mut impl ForegroundOps) -> PreCheck {
    if !req.token.is_live() || !ops.is_window_visible(req.hwnd) {
        return PreCheck::Abort { observed: None };
    }
    let foreground = ops.get_foreground();
    if foreground == req.hwnd {
        return PreCheck::AlreadyOurs(foreground);
    }
    if foreground != req.expected_foreground {
        return PreCheck::Abort {
            observed: Some(foreground),
        };
    }
    PreCheck::Ready(foreground)
}

fn run_foreground_helper_job(
    req: &ForegroundRequest,
    ops: &mut impl ForegroundOps,
) -> HelperOutcome {
    use std::time::{Duration, Instant};
    let target = req.hwnd;
    if !req.over_game {
        // Ordinary desktop (20f6f5e): single-shot switch off the UI thread with no backoff
        // retries, no settle sleep, and no reply-slot locking; still fences cancelled or
        // hidden sessions so a late completion never steals focus from a newer capture.
        if !req.token.is_live() || !ops.is_window_visible(target) {
            return HelperOutcome {
                set: false,
                post: false,
                observed_foreground: 0,
            };
        }
        let foreground = ops.get_foreground();
        let set = if foreground == target {
            true
        } else {
            let their_thread = ops.window_thread(foreground);
            let our_thread = ops.current_thread();
            let attached = their_thread != 0
                && their_thread != our_thread
                && ops.attach_thread_input(our_thread, their_thread, true);
            let set = if req.token.is_live() && ops.is_window_visible(target) {
                ops.set_foreground(target)
            } else {
                false
            };
            if attached {
                let _ = ops.attach_thread_input(our_thread, their_thread, false);
            }
            set
        };
        return HelperOutcome {
            set,
            post: req.token.is_live() || set,
            observed_foreground: foreground,
        };
    }
    let mut set = false;
    let mut switched = false;
    struct ObservedFg {
        all: ObservedHwnds,
        last: isize,
        foreign: Option<isize>,
    }
    impl ObservedFg {
        fn note(&mut self, req: &ForegroundRequest, fg: isize) {
            self.last = fg;
            if is_foreign_to_request(req, fg) {
                self.all.push_foreign(fg);
                if self.foreign.is_none() {
                    self.foreign = Some(fg);
                }
                if let Some(revoke) = &req.restore_revoke {
                    revoke.revoke();
                }
            } else {
                self.all.push_dedup(fg);
            }
        }
    }
    let mut obs = ObservedFg {
        all: ObservedHwnds::new(),
        last: 0,
        foreign: None,
    };
    for attempt in 0..2u8 {
        if attempt > 0 {
            match check_before_attach(req, ops) {
                PreCheck::AlreadyOurs(fg) => {
                    obs.note(req, fg);
                    set = true;
                    break;
                }
                PreCheck::Abort { observed } => {
                    if let Some(fg) = observed {
                        obs.note(req, fg);
                    }
                    break;
                }
                PreCheck::Ready(fg) => {
                    obs.note(req, fg);
                }
            }
            let mut waited = Duration::ZERO;
            let mut backoff_aborted = false;
            while waited < HELPER_RETRY_WAIT {
                let slice = HELPER_RETRY_SLICE.min(HELPER_RETRY_WAIT - waited);
                ops.sleep(slice);
                waited += slice;
                if !req.token.is_live() {
                    backoff_aborted = true;
                    break;
                }
                let cur = ops.get_foreground();
                obs.note(req, cur);
                if cur == target {
                    set = true;
                    backoff_aborted = true;
                    break;
                }
                if is_foreign_to_request(req, cur) {
                    backoff_aborted = true;
                    break;
                }
            }
            if backoff_aborted {
                break;
            }
        }
        let foreground = match check_before_attach(req, ops) {
            PreCheck::AlreadyOurs(fg) => {
                obs.note(req, fg);
                set = true;
                break;
            }
            PreCheck::Abort { observed } => {
                if let Some(fg) = observed {
                    obs.note(req, fg);
                }
                break;
            }
            PreCheck::Ready(fg) => {
                obs.note(req, fg);
                fg
            }
        };
        let their_thread = ops.window_thread(foreground);
        let our_thread = ops.current_thread();
        let attached = their_thread != 0
            && their_thread != our_thread
            && ops.attach_thread_input(our_thread, their_thread, true);
        // Recheck token, visibility, and expected foreground AFTER attaching (blocking on
        // the foreground thread's input queue may have spanned cancellation or Alt+Tab) and
        // ALWAYS detach before returning or looping.
        let post_attach = check_before_attach(req, ops);
        let mut aborted = false;
        match post_attach {
            PreCheck::AlreadyOurs(fg) => {
                obs.note(req, fg);
                set = true;
            }
            PreCheck::Ready(fg) => {
                obs.note(req, fg);
                set = ops.set_foreground(target);
                switched |= set;
            }
            PreCheck::Abort { observed } => {
                if let Some(fg) = observed {
                    obs.note(req, fg);
                }
                aborted = true;
            }
        }
        if attached {
            let _ = ops.attach_thread_input(our_thread, their_thread, false);
        }
        if aborted || matches!(post_attach, PreCheck::AlreadyOurs(_)) {
            break;
        }
        if set {
            let settled = Instant::now();
            loop {
                let cur = ops.get_foreground();
                obs.note(req, cur);
                if cur == target || !req.token.is_live() || !ops.is_window_visible(target) {
                    break;
                }
                if is_foreign_to_request(req, cur) || settled.elapsed() >= HELPER_SETTLE_WAIT {
                    break;
                }
                ops.sleep(Duration::from_millis(1));
            }
            if !req.token.is_live() || obs.last == target || obs.foreign.is_some() {
                break;
            }
        }
    }
    let final_observed = obs.foreign.unwrap_or(obs.last);
    let final_set = set && obs.foreign.is_none();
    let outcome = HelperOutcome {
        set: final_set,
        post: req.token.is_live() || switched || obs.foreign.is_some(),
        observed_foreground: final_observed,
    };
    req.reply.store(ForegroundReply {
        set: outcome.set,
        observed: obs.all,
        observed_foreground: outcome.observed_foreground,
    });
    outcome
}

/// Arguments for a foreground restore executed off the UI thread
/// ([`restore_foreground_on_helper`]).
#[derive(Clone, Debug)]
pub struct RestoreForegroundRequest {
    /// Window to hand the foreground back to (the game/app the overlay opened over).
    pub target: isize,
    /// Overlay window handles that currently own (or just owned) the foreground. The helper
    /// aborts without stealing focus if another app has taken the foreground.
    pub expected_ours: Vec<isize>,
    /// Bounded deadline until which `GetForegroundWindow() == 0` is accepted (only during
    /// window hide transitions, so an ambiguous null foreground during a later Alt+Tab can
    /// never be stolen).
    pub allow_none_until: Option<std::time::Instant>,
    /// Generation of the take request this repair belongs to (`0` for close-time restores).
    pub take_generation: usize,
    /// Optional window to notify on completion (`lparam = 1` when restored or already on
    /// `target`, `0` otherwise); `0` disables completion notifications.
    pub notify_hwnd: isize,
    /// Message ID posted to `notify_hwnd` when non-zero.
    pub msg: u32,
    /// `wParam` payload posted alongside `msg` (typically the caller's restore generation).
    pub wparam: usize,
    /// Live token cancelled whenever a newer acquisition starts, ownership is confirmed,
    /// a new overlay session starts, or windows are destroyed.
    pub token: ForegroundToken,
    /// Shared reply slot populated by the restore worker with every foreground HWND observed
    /// so the UI thread permanently revokes restore permission on any foreign observation.
    pub reply: RestoreReplySlot,
    /// Per-session permanent restore revocation flag; checked before restoring (including
    /// on null foreground) and permanently tripped if the worker observes any foreign window.
    pub restore_revoke: RestoreRevoke,
}

trait RestoreOps {
    fn get_foreground(&mut self) -> isize;
    fn is_window_restorable(&mut self, hwnd: isize) -> bool;
    fn set_foreground(&mut self, hwnd: isize) -> bool;
    fn now(&self) -> std::time::Instant;
}

struct Win32RestoreOps;

impl RestoreOps for Win32RestoreOps {
    fn get_foreground(&mut self) -> isize {
        // SAFETY: plain Win32 query.
        unsafe { GetForegroundWindow().0 as isize }
    }

    fn is_window_restorable(&mut self, hwnd: isize) -> bool {
        let target = HWND(hwnd as *mut _);
        // SAFETY: plain Win32 validity queries; invalid handles return false harmlessly.
        unsafe { IsWindow(Some(target)).as_bool() && !IsIconic(target).as_bool() }
    }

    fn set_foreground(&mut self, hwnd: isize) -> bool {
        // SAFETY: plain Win32 call; invalid handle fails harmlessly.
        unsafe { SetForegroundWindow(HWND(hwnd as *mut _)).as_bool() }
    }

    fn now(&self) -> std::time::Instant {
        std::time::Instant::now()
    }
}

fn run_restore_foreground_job(req: &RestoreForegroundRequest, ops: &mut impl RestoreOps) -> bool {
    let mut observed = ObservedHwnds::new();
    if req.target == 0
        || !req.token.is_live()
        || req.restore_revoke.is_revoked()
        || !ops.is_window_restorable(req.target)
    {
        req.reply.store(RestoreReply {
            restored: false,
            observed,
        });
        return false;
    }
    let current = ops.get_foreground();
    observed.push_dedup(current);
    if current == req.target {
        req.reply.store(RestoreReply {
            restored: true,
            observed,
        });
        return true;
    }
    let ours = if current == 0 {
        !req.restore_revoke.is_revoked()
            && req.allow_none_until.is_some_and(|until| ops.now() <= until)
    } else if req.expected_ours.contains(&current) {
        true
    } else {
        // Any non-zero window that is neither `req.target` nor our overlay revokes restore
        // permission permanently for this session (including any queued hide-time null
        // allowance).
        req.restore_revoke.revoke();
        false
    };
    if !ours || !req.token.is_live() || req.restore_revoke.is_revoked() {
        req.reply.store(RestoreReply {
            restored: false,
            observed,
        });
        return false;
    }
    let ok = ops.set_foreground(req.target);
    req.reply.store(RestoreReply {
        restored: ok,
        observed,
    });
    ok
}

/// Operations hook for exercising the real foreground helper worker guards in crate tests
/// without touching live Win32 foreground state.
#[cfg(any(test, feature = "test-support"))]
pub trait TestForegroundOps {
    /// Returns the simulated current foreground HWND (`0` for none).
    fn get_foreground(&mut self) -> isize;
    /// Returns whether `hwnd` is visible and valid.
    fn is_window_visible(&mut self, hwnd: isize) -> bool;
    /// Returns the thread ID owning `hwnd` (`0` for none).
    fn window_thread(&mut self, hwnd: isize) -> u32;
    /// Returns the worker's simulated thread ID.
    fn current_thread(&self) -> u32;
    /// Simulates `AttachThreadInput(from, to, attach)`.
    fn attach_thread_input(&mut self, from: u32, to: u32, attach: bool) -> bool;
    /// Simulates `SetForegroundWindow(hwnd)`.
    fn set_foreground(&mut self, hwnd: isize) -> bool;
    /// Simulates sleeping for `d` during backoff or settle loops.
    fn sleep(&mut self, d: std::time::Duration);
}

/// Runs the real production foreground helper job (`run_foreground_helper_job`) against `ops`,
/// populating `req.reply` and returning `(set, post, observed_foreground)`.
#[cfg(any(test, feature = "test-support"))]
pub fn run_foreground_helper_for_test(
    req: &ForegroundRequest,
    ops: &mut impl TestForegroundOps,
) -> (bool, bool, isize) {
    struct Adapter<'a, T>(&'a mut T);
    impl<T: TestForegroundOps> ForegroundOps for Adapter<'_, T> {
        fn get_foreground(&mut self) -> isize {
            self.0.get_foreground()
        }
        fn is_window_visible(&mut self, hwnd: isize) -> bool {
            self.0.is_window_visible(hwnd)
        }
        fn window_thread(&mut self, hwnd: isize) -> u32 {
            self.0.window_thread(hwnd)
        }
        fn current_thread(&self) -> u32 {
            self.0.current_thread()
        }
        fn attach_thread_input(&mut self, from: u32, to: u32, attach: bool) -> bool {
            self.0.attach_thread_input(from, to, attach)
        }
        fn set_foreground(&mut self, hwnd: isize) -> bool {
            self.0.set_foreground(hwnd)
        }
        fn sleep(&mut self, d: std::time::Duration) {
            self.0.sleep(d);
        }
    }
    let outcome = run_foreground_helper_job(req, &mut Adapter(ops));
    (outcome.set, outcome.post, outcome.observed_foreground)
}

/// Operations hook for exercising the real restore helper worker guards in crate tests
/// without touching live Win32 foreground state.
#[cfg(any(test, feature = "test-support"))]
pub trait TestRestoreOps {
    /// Returns the simulated current foreground HWND (`0` for none).
    fn get_foreground(&mut self) -> isize;
    /// Returns whether `hwnd` is a live non-minimized window.
    fn is_window_restorable(&mut self, hwnd: isize) -> bool;
    /// Simulates `SetForegroundWindow(hwnd)`.
    fn set_foreground(&mut self, hwnd: isize) -> bool;
    /// Returns the worker's simulated current timestamp for bounded `allow_none_until` checks.
    fn now(&self) -> std::time::Instant;
}

/// Runs the real production restore foreground helper job (`run_restore_foreground_job`)
/// against `ops`.
#[cfg(any(test, feature = "test-support"))]
pub fn run_restore_foreground_for_test(
    req: &RestoreForegroundRequest,
    ops: &mut impl TestRestoreOps,
) -> bool {
    struct Adapter<'a, T>(&'a mut T);
    impl<T: TestRestoreOps> RestoreOps for Adapter<'_, T> {
        fn get_foreground(&mut self) -> isize {
            self.0.get_foreground()
        }
        fn is_window_restorable(&mut self, hwnd: isize) -> bool {
            self.0.is_window_restorable(hwnd)
        }
        fn set_foreground(&mut self, hwnd: isize) -> bool {
            self.0.set_foreground(hwnd)
        }
        fn now(&self) -> std::time::Instant {
            self.0.now()
        }
    }
    run_restore_foreground_job(req, &mut Adapter(ops))
}

enum ForegroundHelperJob {
    Take(ForegroundRequest),
    Restore(RestoreForegroundRequest),
}

impl ForegroundHelperJob {
    fn token(&self) -> &ForegroundToken {
        match self {
            Self::Take(req) => &req.token,
            Self::Restore(req) => &req.token,
        }
    }
}

/// If a live helper job runs longer than this without returning, new requests treat that
/// worker as stalled and move to a fresh worker rather than queueing behind it. Cancelled
/// in-flight jobs trigger replacement immediately so subsequent captures never wait.
const HELPER_STALL_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(250);

/// Upper bound on retired workers simultaneously blocked inside OS foreground calls so a
/// pathological hang cannot spawn unbounded threads. Once a retired worker unblocks, it
/// exits immediately and frees its slot.
const MAX_RETIRED_HELPER_WORKERS: usize = 8;

struct RunningHelperJob {
    started: std::time::Instant,
    token: ForegroundToken,
}

struct HelperQueueState {
    queue: VecDeque<ForegroundHelperJob>,
    active_epoch: u64,
    worker_live: bool,
    running: Option<RunningHelperJob>,
    retired_workers: usize,
    shutdown: bool,
}

struct HelperShared {
    state: Mutex<HelperQueueState>,
    cond: Condvar,
}

type HelperJobRunner = Box<dyn FnMut(ForegroundHelperJob) + Send>;
type HelperRunnerFactory = Arc<dyn Fn() -> HelperJobRunner + Send + Sync>;

struct ForegroundHelperPool {
    shared: Arc<HelperShared>,
    stall_timeout: std::time::Duration,
    max_retired: usize,
    make_runner: HelperRunnerFactory,
}

struct WorkerExitGuard {
    shared: Arc<HelperShared>,
    my_epoch: u64,
}

impl Drop for WorkerExitGuard {
    fn drop(&mut self) {
        let mut state = crate::lock(&self.shared.state);
        if state.active_epoch == self.my_epoch {
            state.worker_live = false;
            state.running = None;
        } else {
            state.retired_workers = state.retired_workers.saturating_sub(1);
            #[cfg(any(test, feature = "test-support"))]
            self.shared.cond.notify_all();
        }
    }
}

impl ForegroundHelperPool {
    fn new(
        stall_timeout: std::time::Duration,
        max_retired: usize,
        make_runner: HelperRunnerFactory,
    ) -> Self {
        Self {
            shared: Arc::new(HelperShared {
                state: Mutex::new(HelperQueueState {
                    queue: VecDeque::new(),
                    active_epoch: 0,
                    worker_live: false,
                    running: None,
                    retired_workers: 0,
                    shutdown: false,
                }),
                cond: Condvar::new(),
            }),
            stall_timeout,
            max_retired,
            make_runner,
        }
    }

    fn spawn_worker(&self, my_epoch: u64) -> bool {
        let shared = Arc::clone(&self.shared);
        let make_runner = Arc::clone(&self.make_runner);
        std::thread::Builder::new()
            .name("snip-foreground".into())
            .spawn(move || {
                let _guard = WorkerExitGuard {
                    shared: Arc::clone(&shared),
                    my_epoch,
                };
                let mut run_job = (make_runner)();
                loop {
                    let job = {
                        let mut state = crate::lock(&shared.state);
                        loop {
                            if state.active_epoch != my_epoch {
                                return;
                            }
                            if let Some(job) = state.queue.pop_front() {
                                state.running = Some(RunningHelperJob {
                                    started: std::time::Instant::now(),
                                    token: job.token().clone(),
                                });
                                break job;
                            }
                            if state.shutdown {
                                return;
                            }
                            state = shared.cond.wait(state).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    run_job(job);
                    let mut state = crate::lock(&shared.state);
                    if state.active_epoch == my_epoch {
                        state.running = None;
                    } else {
                        return;
                    }
                }
            })
            .is_ok()
    }

    fn enqueue(&self, job: ForegroundHelperJob) -> bool {
        let mut state = crate::lock(&self.shared.state);
        if state.shutdown {
            return false;
        }
        let stalled = state.worker_live
            && state
                .running
                .as_ref()
                .is_some_and(|r| !r.token.is_live() || r.started.elapsed() >= self.stall_timeout);
        if stalled {
            if state.retired_workers >= self.max_retired {
                return false;
            }
            state.active_epoch = state.active_epoch.wrapping_add(1).max(1);
            state.retired_workers += 1;
            state.worker_live = false;
            state.running = None;
            let next_epoch = state.active_epoch;
            if !self.spawn_worker(next_epoch) {
                return false;
            }
            state.worker_live = true;
        } else if !state.worker_live {
            let next_epoch = state.active_epoch.max(1);
            state.active_epoch = next_epoch;
            if !self.spawn_worker(next_epoch) {
                return false;
            }
            state.worker_live = true;
        }
        state.queue.push_back(job);
        self.shared.cond.notify_all();
        true
    }
}

fn run_win32_helper_job(job: ForegroundHelperJob) {
    let mut take_ops = Win32ForegroundOps;
    let mut restore_ops = Win32RestoreOps;
    match job {
        ForegroundHelperJob::Take(req) => {
            let outcome = run_foreground_helper_job(&req, &mut take_ops);
            if outcome.post {
                let target = HWND(req.hwnd as *mut _);
                // SAFETY: posting to a window handle; a vanished one fails harmlessly.
                let _ = unsafe {
                    PostMessageW(
                        Some(target),
                        req.msg,
                        WPARAM(req.wparam),
                        LPARAM(isize::from(outcome.set)),
                    )
                };
            }
        }
        ForegroundHelperJob::Restore(req) => {
            let ok = run_restore_foreground_job(&req, &mut restore_ops);
            if !ok && req.token.is_live() {
                tracing::warn!(
                    take_generation = req.take_generation,
                    "foreground helper: restore did not hand back foreground"
                );
            }
            if req.notify_hwnd != 0 && req.msg != 0 {
                let notify = HWND(req.notify_hwnd as *mut _);
                // SAFETY: posting to a window handle; a vanished one fails harmlessly.
                let _ = unsafe {
                    PostMessageW(
                        Some(notify),
                        req.msg,
                        WPARAM(req.wparam),
                        LPARAM(isize::from(ok)),
                    )
                };
            }
        }
    }
}

fn foreground_helper_pool() -> &'static ForegroundHelperPool {
    use std::sync::OnceLock;
    static HELPER: OnceLock<ForegroundHelperPool> = OnceLock::new();
    HELPER.get_or_init(|| {
        ForegroundHelperPool::new(
            HELPER_STALL_TIMEOUT,
            MAX_RETIRED_HELPER_WORKERS,
            Arc::new(|| Box::new(run_win32_helper_job)),
        )
    })
}

/// Testable instance of the production foreground helper worker pool (`ForegroundHelperPool`)
/// backed by caller-supplied `TestForegroundOps` and `TestRestoreOps` factories, so tests can
/// exercise real stalled workers, fresh-worker replacement, and retired-worker cleanup without
/// touching live Win32 foreground state.
#[cfg(any(test, feature = "test-support"))]
pub struct TestForegroundHelper {
    pool: ForegroundHelperPool,
}

#[cfg(any(test, feature = "test-support"))]
impl TestForegroundHelper {
    /// Creates a new isolated worker pool running the exact production stall-detection and
    /// worker-replacement logic against custom `take_ops`, `restore_ops`, and completion
    /// notification (`on_post(hwnd, msg, wparam, succeeded)`) callbacks.
    pub fn new<FT, FR, T, R, P>(
        stall_timeout: std::time::Duration,
        max_retired: usize,
        make_take_ops: FT,
        make_restore_ops: FR,
        on_post: P,
    ) -> Self
    where
        FT: Fn() -> T + Send + Sync + 'static,
        FR: Fn() -> R + Send + Sync + 'static,
        T: TestForegroundOps + Send + 'static,
        R: TestRestoreOps + Send + 'static,
        P: Fn(isize, u32, usize, bool) + Send + Sync + 'static,
    {
        let make_take = Arc::new(make_take_ops);
        let make_restore = Arc::new(make_restore_ops);
        let post = Arc::new(on_post);
        let pool = ForegroundHelperPool::new(
            stall_timeout,
            max_retired,
            Arc::new(move || {
                let make_take = Arc::clone(&make_take);
                let make_restore = Arc::clone(&make_restore);
                let post = Arc::clone(&post);
                let mut take_ops = (make_take)();
                let mut restore_ops = (make_restore)();
                Box::new(move |job| match job {
                    ForegroundHelperJob::Take(req) => {
                        let (set, should_post, _) =
                            run_foreground_helper_for_test(&req, &mut take_ops);
                        if should_post {
                            (post)(req.hwnd, req.msg, req.wparam, set);
                        }
                    }
                    ForegroundHelperJob::Restore(req) => {
                        let ok = run_restore_foreground_for_test(&req, &mut restore_ops);
                        if req.notify_hwnd != 0 && req.msg != 0 {
                            (post)(req.notify_hwnd, req.msg, req.wparam, ok);
                        }
                    }
                })
            }),
        );
        Self { pool }
    }

    /// Enqueues a [`ForegroundRequest`] onto this test helper pool.
    pub fn enqueue_take(&self, req: ForegroundRequest) -> bool {
        self.pool.enqueue(ForegroundHelperJob::Take(req))
    }

    /// Active worker generation (increments whenever a stalled worker is replaced).
    pub fn active_epoch(&self) -> u64 {
        crate::lock(&self.pool.shared.state).active_epoch
    }

    /// Number of retired workers still blocked in an old job.
    pub fn retired_workers(&self) -> usize {
        crate::lock(&self.pool.shared.state).retired_workers
    }

    /// Waits for the last retired worker to leave its old job. A stuck worker
    /// fails the test even when the test runner has no timeout.
    pub fn wait_for_retired(&self) {
        let shared = &self.pool.shared;
        let state = crate::lock(&shared.state);
        let (left, _) = shared
            .cond
            .wait_timeout_while(state, std::time::Duration::from_secs(60), |s| {
                s.retired_workers != 0
            })
            .unwrap_or_else(|e| e.into_inner());
        let count = left.retired_workers;
        drop(left);
        assert_eq!(count, 0, "a retired worker did not leave");
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for TestForegroundHelper {
    fn drop(&mut self) {
        let mut state = crate::lock(&self.pool.shared.state);
        state.shutdown = true;
        self.pool.shared.cond.notify_all();
    }
}

/// The foreground switch of [`try_foreground`] without its `SetFocus`, done on a helper
/// thread so the thread that owns `hwnd` keeps painting while the program in front lets
/// go. Windows grants the foreground per process, so the helper has the UI thread's right.
///
/// Ordinary desktop requests (`!req.over_game`) run a lightweight single-shot switch (matching
/// 20f6f5e) without backoff, settle sleeps, or reply-slot locking. Game requests
/// (`req.over_game`) run the fail-closed pre-check, backoff, settle, and observation-logging
/// path. If the active worker is stalled on a cancelled or timed-out OS call, new requests
/// move to a fresh worker rather than queueing behind the stall.
/// False when no helper worker can be started (or the retired-worker cap is reached).
pub fn take_foreground_on_helper(req: ForegroundRequest) -> bool {
    foreground_helper_pool().enqueue(ForegroundHelperJob::Take(req))
}

/// Restores foreground to `req.target` on the same helper pool as
/// [`take_foreground_on_helper`] (preserving FIFO ordering while healthy, and replacing a
/// stalled worker if an earlier OS call hung), after rechecking the live token, window
/// validity, and current foreground ownership.
/// False when no helper worker can be started.
pub fn restore_foreground_on_helper(req: RestoreForegroundRequest) -> bool {
    foreground_helper_pool().enqueue(ForegroundHelperJob::Restore(req))
}

/// Lets the process `pid` bring a window to the front, as a launch that hands work to it
/// must (snip-ui sending Core a capture). Fails harmlessly when this program holds no such
/// right (it is not in front and did not receive the last input).
pub fn allow_foreground(pid: u32) {
    // SAFETY: a plain call with a process id.
    let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(pid) };
}

/// How long [`allow_foreground_once_ready`] waits for the new process's first thread to use
/// windows. It takes milliseconds; past this the first grant stands.
const READY_WAIT: std::time::Duration = std::time::Duration::from_millis(500);
/// How often it looks.
const READY_POLL: std::time::Duration = std::time::Duration::from_millis(1);

/// [`allow_foreground`] for a process just started, whose first thread is `thread`. Windows
/// gives the right to one of the process's threads that use windows. A new process has none
/// for its first milliseconds, and a grant then lets every process take the front, until the
/// user's next input or the next grant. So the right is granted at once, while this program
/// is sure to hold it, and again as soon as that thread is there, which leaves it to that
/// process alone. Only those milliseconds stay open to others.
///
/// Waits up to [`READY_WAIT`] without asking the new process anything: call it off the UI
/// thread.
pub fn allow_foreground_once_ready(pid: u32, thread: u32) {
    grant_once_ready(
        || allow_foreground(pid),
        || uses_windows(thread),
        READY_WAIT,
        READY_POLL,
    );
}

/// `grant`, then, once `ready` within `wait` (asked every `poll`), `grant` again.
fn grant_once_ready(
    grant: impl Fn(),
    ready: impl Fn() -> bool,
    wait: std::time::Duration,
    poll: std::time::Duration,
) {
    // Looked at first: a thread there before the grant makes the first one enough.
    let was_ready = ready();
    grant();
    if was_ready {
        return;
    }
    let started = std::time::Instant::now();
    while !ready() {
        if started.elapsed() >= wait {
            return;
        }
        std::thread::sleep(poll);
    }
    grant();
}

/// Whether `thread` (of any process) uses windows: it has an input queue, which it gets with
/// its first call into Windows' window system.
fn uses_windows(thread: u32) -> bool {
    let mut info = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    // 0 would ask about the thread in front.
    // SAFETY: `info` is a live local with its size set.
    thread != 0 && unsafe { GetGUIThreadInfo(thread, &mut info) }.is_ok()
}

/// Restores `hwnd` if it is minimised, then brings it to the foreground with the keyboard
/// focus ([`take_foreground`]). For a program that a second launch of itself asked to show
/// a window it already has: that launch hands over its right to the foreground first
/// (`single_instance` does). Call it on the thread that owns `hwnd`.
pub fn bring_to_front(hwnd: isize) -> bool {
    let target = HWND(hwnd as *mut _);
    // SAFETY: plain calls; an invalid window handle makes them fail, not misbehave.
    unsafe {
        if IsIconic(target).as_bool() {
            let _ = ShowWindow(target, SW_RESTORE);
        }
    }
    take_foreground(hwnd)
}

/// What `GetThreadPriority` returns on failure (`THREAD_PRIORITY_ERROR_RETURN`, in a
/// `windows` feature this crate does not otherwise need).
const THREAD_PRIORITY_ERROR_RETURN: i32 = 0x7FFF_FFFF;

/// The MMCSS task the UI thread joins while the overlay is open ([`raise_priority`]).
/// "Games" (Scheduling Category Medium by default: priorities 16 to 22 while its program is
/// in front, with SystemResponsiveness' share of the processor left to other work) is
/// meant for a program's frame loop; "Pro Audio" (High, 23 to 26) would sit above nearly
/// everything for a UI thread that also handles input, and "Capture" is for media capture.
pub const MMCSS_TASK: &str = "Games";
/// Static UTF-16 form of [`MMCSS_TASK`] so [`raise_priority`] avoids a heap allocation on
/// the overlay's open path.
const MMCSS_TASK_WIDE: PCWSTR = w!("Games");

/// The process's priority class and the calling thread's priority, raised for a while
/// (see [`raise_priority`]) and put back as they were when dropped, the thread's MMCSS
/// registration first. Drop it on the thread that made it.
#[derive(Debug)]
pub struct PriorityBoost {
    /// The process's class before, when it was changed.
    class: Option<PROCESS_CREATION_FLAGS>,
    /// The thread's priority before, when it was changed.
    thread: Option<THREAD_PRIORITY>,
    /// The thread's MMCSS task ([`MMCSS_TASK`]) while it is in it.
    mmcss: Option<HANDLE>,
    /// Why the thread could not join the task.
    mmcss_error: Option<WinError>,
    /// Whether the thread's priority within the task was raised (`AvSetMmThreadPriority`).
    mmcss_high: bool,
}

impl PriorityBoost {
    /// Whether anything was raised; for the log.
    pub fn raised(&self) -> (bool, bool) {
        (self.class.is_some(), self.thread.is_some())
    }

    /// For the log: whether the thread joined [`MMCSS_TASK`] (with its priority within the
    /// task raised to High, `true` inside), or why not.
    pub fn mmcss(&self) -> Result<bool, WinError> {
        self.mmcss_error.map_or(Ok(self.mmcss_high), Err)
    }
}

/// Opts this process out of execution-speed power throttling (EcoQoS): `SetProcessInformation`
/// with `ProcessPowerThrottling`, control mask `PROCESS_POWER_THROTTLING_EXECUTION_SPEED` and
/// state mask 0, Microsoft's "HighQoS" example. Without it Windows infers the level, and a
/// process with no visible window (Core between captures) may be classed as background work:
/// on a hybrid processor on battery, efficiency cores and a lower clock for the key's hand-off,
/// the freeze and the first frame. Core idles in blocking waits, so asking for full speed
/// costs no power. Only an error to log if Windows refuses.
pub fn opt_out_of_power_throttling() -> Result<(), WinError> {
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: 0,
    };
    // SAFETY: the pseudo handle of this process (full access); `state` is a live local of the
    // size passed.
    unsafe {
        SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            (&raw const state).cast(),
            size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
    }
    .map_err(|e| WinError::from_win("SetProcessInformation(ProcessPowerThrottling)", &e))
}

type NtSetTimerResolutionFn = unsafe extern "system" fn(u32, u8, *mut u32) -> i32;

fn nt_set_timer_resolution() -> Option<NtSetTimerResolutionFn> {
    static F: OnceLock<Option<NtSetTimerResolutionFn>> = OnceLock::new();
    *F.get_or_init(|| {
        // SAFETY: `ntdll.dll` stays loaded for the lifetime of every Windows process.
        let module = unsafe { GetModuleHandleW(w!("ntdll.dll")) }.ok()?;
        // SAFETY: `module` is a live module handle and `"NtSetTimerResolution"` is NUL-terminated.
        let proc = unsafe { GetProcAddress(module, s!("NtSetTimerResolution")) }?;
        // SAFETY: ntdll exports
        // `NTSTATUS NtSetTimerResolution(ULONG DesiredResolution, BOOLEAN SetResolution, PULONG CurrentResolution)`.
        Some(unsafe {
            std::mem::transmute::<unsafe extern "system" fn() -> isize, NtSetTimerResolutionFn>(
                proc,
            )
        })
    })
}

/// Workaround for a graphics-driver timer-resolution leak (not a fix to the driver itself):
/// clears any outstanding per-process global timer-resolution request left behind in this
/// process, such as Intel `igd10umt64xe.dll` (`32.0.101.9150`) requesting `0.500 ms`
/// (`5000` × 100 ns) via `NtSetTimerResolution` after DirectComposition surface and swap-chain
/// `Present` and never releasing it.
///
/// Core itself uses `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION` waitable timers rather than
/// raising the platform tick, so releasing this process's request while idle lets Windows
/// return to its default tick. Note that `NtSetTimerResolution(0, 0, ...)` clears *any*
/// `NtSetTimerResolution` / `timeBeginPeriod` request held by this process (including DLLs
/// loaded into it), so callers should only invoke this while idle. It only affects the
/// current process's request and leaves other processes untouched.
///
/// Returns `true` when Windows cleared an active request (`STATUS_SUCCESS`), or `false` when
/// none was set (`STATUS_TIMER_RESOLUTION_NOT_SET`) or the export is unavailable.
pub fn release_timer_resolution() -> bool {
    let Some(f) = nt_set_timer_resolution() else {
        return false;
    };
    let mut current = 0u32;
    // SAFETY: `current` is a live local; passing `SetResolution = 0` (FALSE) only clears this
    // process's own timer-resolution request and leaves other processes untouched.
    unsafe { f(0, 0, &mut current) == 0 }
}

/// Raises the process to Above Normal and the calling thread to Highest, so the overlay's
/// frames are not held up behind a busy full-screen game. Neither needs a privilege. A
/// process already above Above Normal (or a thread already at Highest or above) is left
/// alone; a change Windows refuses (a job object may cap the priority) is skipped.
///
/// The thread also joins the MMCSS task [`MMCSS_TASK`] (`AvSetMmThreadCharacteristicsW`),
/// at High priority within it (`AvSetMmThreadPriority`): the Multimedia Class Scheduler
/// then keeps it scheduled ahead of ordinary work, so a refresh does not go without a frame
/// when another thread holds the processor. MMCSS sets the thread's priority itself while
/// it is registered; dropping the boost leaves the task first (`AvRevertMmThreadCharacteristics`).
/// A refusal (the service off, the task missing) is only reported ([`PriorityBoost::mmcss`]).
pub fn raise_priority() -> PriorityBoost {
    // SAFETY: pseudo handles of the current process and thread; plain calls.
    unsafe {
        let process = GetCurrentProcess();
        let before = GetPriorityClass(process);
        let low = [
            IDLE_PRIORITY_CLASS.0,
            BELOW_NORMAL_PRIORITY_CLASS.0,
            NORMAL_PRIORITY_CLASS.0,
        ];
        let class = (before != 0 && low.contains(&before))
            .then_some(PROCESS_CREATION_FLAGS(before))
            .filter(|_| SetPriorityClass(process, ABOVE_NORMAL_PRIORITY_CLASS).is_ok());
        let thread_handle = GetCurrentThread();
        let was = GetThreadPriority(thread_handle);
        let thread = (was != THREAD_PRIORITY_ERROR_RETURN && was < THREAD_PRIORITY_HIGHEST.0)
            .then_some(THREAD_PRIORITY(was))
            .filter(|_| SetThreadPriority(thread_handle, THREAD_PRIORITY_HIGHEST).is_ok());
        let mut index = 0u32;
        let joined = AvSetMmThreadCharacteristicsW(MMCSS_TASK_WIDE, &mut index)
            .map_err(|e| WinError::from_win("AvSetMmThreadCharacteristicsW", &e));
        let mmcss_high = joined
            .as_ref()
            .is_ok_and(|h| AvSetMmThreadPriority(*h, AVRT_PRIORITY_HIGH).is_ok());
        PriorityBoost {
            class,
            thread,
            mmcss: joined.ok(),
            mmcss_error: joined.err(),
            mmcss_high,
        }
    }
}

impl Drop for PriorityBoost {
    fn drop(&mut self) {
        // SAFETY: pseudo handles of the current process and thread; plain calls.
        unsafe {
            // Left first, so the thread's own priority is the one MMCSS took over.
            if let Some(h) = self.mmcss.take() {
                let _ = AvRevertMmThreadCharacteristics(h);
            }
            if let Some(t) = self.thread.take() {
                let _ = SetThreadPriority(GetCurrentThread(), t);
            }
            if let Some(c) = self.class.take() {
                let _ = SetPriorityClass(GetCurrentProcess(), c);
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Helpers for the other modules

/// `s` as UTF-16 with a closing NUL.
pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The text before the first NUL.
fn until_nul(buf: &[u16]) -> String {
    let end = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// Creates a window of class `class` (registered here if needed) that is never shown. Its
/// title is the class name. A message-only window gets no broadcasts; a hidden top-level
/// one gets power and display broadcasts too.
pub(crate) fn create_window(
    class: &[u16],
    proc: WNDPROC,
    message_only: bool,
) -> Result<HWND, WinError> {
    // SAFETY: no module name means this program's own module.
    let module = unsafe { GetModuleHandleW(None) }
        .map_err(|e| WinError::from_win("GetModuleHandleW", &e))?;
    let wc = WNDCLASSW {
        lpfnWndProc: proc,
        hInstance: module.into(),
        lpszClassName: PCWSTR(class.as_ptr()),
        ..Default::default()
    };
    // SAFETY: `wc` is filled in and `class` is NUL-terminated and outlives the class: callers
    // pass names that stay alive or are registered again with the same text.
    if unsafe { RegisterClassW(&wc) } == 0 {
        let e = windows::core::Error::from_thread();
        if e.code() != ERROR_CLASS_ALREADY_EXISTS.to_hresult() {
            return Err(WinError::from_win("RegisterClassW", &e));
        }
    }
    let parent = message_only.then_some(HWND_MESSAGE);
    // SAFETY: the class is registered; the strings are NUL-terminated and outlive the call.
    unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            PCWSTR(class.as_ptr()),
            PCWSTR(class.as_ptr()),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            parent,
            None,
            Some(module.into()),
            None,
        )
    }
    .map_err(|e| WinError::from_win("CreateWindowExW", &e))
}

/// Runs this thread's message loop until `WM_QUIT`.
pub(crate) fn run_message_loop() {
    let mut msg = MSG::default();
    // SAFETY: `msg` is valid for each call; the loop ends on WM_QUIT (0) or an error (-1).
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        // SAFETY: `msg` was filled in by GetMessageW.
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_monitor_without_an_area_does_not_cost_the_others() {
        let monitor = |id, right| Monitor {
            id: MonitorId(id),
            bounds: Rect {
                left: 0,
                top: 0,
                right,
                bottom: 1080,
            },
            scale_percent: 100,
            hdr: false,
        };
        let layout = layout_of(vec![monitor(1, 0), monitor(2, 1920)]).expect("the real monitor");
        assert_eq!(layout.monitors(), [monitor(2, 1920)]);
        assert!(layout_of(vec![monitor(1, 0)]).is_err());
    }

    /// The words follow the user's own formats and time zone, so only what every one of them
    /// shares is certain: a day on, the date is another and the hour the same.
    #[test]
    fn a_time_has_a_date_and_an_hour() {
        // 2026-01-14 10:12 UTC, far from any change of the clocks.
        let noon = 1_768_385_520;
        let (date, time) = local_date_time(noon).expect("a time Windows can show");
        let (next, same) = local_date_time(noon + 86_400).expect("the day after");
        assert_ne!(date, next);
        assert_eq!(time, same);
        assert!(time.contains(':') || time.contains('.'), "{time}");
        assert_ne!(local_date_time(noon + 60).expect("a minute on").1, time);
        assert_eq!(local_date_time(u64::MAX), None);
    }

    /// A thread that has made no call into the window system cannot hold the right to the
    /// foreground; one that has can.
    #[test]
    fn a_thread_uses_windows_from_its_first_call_into_the_window_system() {
        use windows::Win32::System::Threading::GetCurrentThreadId;
        use windows::Win32::UI::WindowsAndMessaging::{PM_NOREMOVE, PeekMessageW};
        assert!(!uses_windows(0), "never the thread in front");
        let (id_tx, id) = std::sync::mpsc::channel();
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let (called_tx, called) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            // SAFETY: plain call.
            id_tx.send(unsafe { GetCurrentThreadId() }).unwrap();
            wait.recv().unwrap();
            let mut msg = MSG::default();
            // SAFETY: `msg` is a live local; it gives this thread its message queue.
            let _ = unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE) };
            called_tx.send(()).unwrap();
            // Kept until it has been looked at.
            let _ = wait.recv();
        });
        let id = id.recv().unwrap();
        assert!(!uses_windows(id), "before its first call");
        go.send(()).unwrap();
        called.recv().unwrap();
        assert!(uses_windows(id), "after it");
        drop(go);
        thread.join().unwrap();
    }

    /// The right is granted at once and again when the new process can hold it; one that
    /// could from the start gets it once, and one that never can keeps the first grant.
    #[test]
    fn the_right_to_the_foreground_is_granted_again_once_the_process_can_hold_it() {
        use std::cell::Cell;
        use std::time::Duration;
        let run = |ready_at: u32, wait: Duration| {
            let (looks, grants) = (Cell::new(0u32), Cell::new(Vec::new()));
            grant_once_ready(
                || {
                    let mut all = grants.take();
                    all.push(looks.get());
                    grants.set(all);
                },
                || {
                    looks.set(looks.get() + 1);
                    looks.get() >= ready_at
                },
                wait,
                Duration::ZERO,
            );
            grants.take()
        };
        // Each grant, by how many looks came before it.
        let long = Duration::from_secs(60);
        assert_eq!(run(1, long), [1]);
        assert_eq!(run(4, long), [1, 4]);
        assert_eq!(run(u32::MAX, Duration::ZERO), [1]);
    }

    #[test]
    fn suppressed_pointer_is_not_hidden() {
        assert!(hidden_flags(0));
        assert!(!hidden_flags(CURSOR_SHOWING.0));
        assert!(!hidden_flags(CURSOR_SUPPRESSED.0));
    }

    use super::*;

    #[test]
    fn only_plain_addresses_reach_windows() {
        for ok in [
            crate::screenclip::DEFAULT_APPS_PAGE,
            "ms-settings:notifications",
            "https://example.com/a%22b?c=1#d",
            "tel:+390905550142",
            "mailto:anna@example.com",
        ] {
            assert!(address_is_plain(ok), "{ok:?}");
        }
        for bad in [
            "",
            "tel:555\" --a=1",
            "https://example.com/a b",
            "https://example.com/\u{202E}x",
            "https://example.com/é",
            "https://example.com/a|b",
            "https://example.com/a^b",
            "https://example.com/\0",
            "https://example.com/\n",
        ] {
            assert!(!address_is_plain(bad), "{bad:?}");
        }
    }

    #[test]
    fn windows_takes_the_power_throttling_opt_out() {
        // A refusal would mean the structure or its size is wrong.
        opt_out_of_power_throttling().unwrap();
    }

    #[test]
    fn release_timer_resolution_clears_a_process_request_and_is_idempotent() {
        let f = nt_set_timer_resolution().expect("ntdll exports NtSetTimerResolution");
        let mut current = 0u32;
        // Start clean in case a graphics driver already raised this test process's tick.
        let _ = release_timer_resolution();
        // SAFETY: `current` is a live local; `SetResolution = 1` sets this process's request.
        assert_eq!(unsafe { f(5000, 1, &mut current) }, 0);
        assert!(release_timer_resolution());
        assert!(!release_timer_resolution());
    }

    #[test]
    fn recording_paths_use_videos_by_default_and_create_named_folders_only_on_save() {
        let videos = videos_folder().unwrap();
        assert_eq!(
            recordings_path_in(&videos, "").unwrap(),
            videos.join("Screen Recordings")
        );
        // A named folder is used as given, and created if missing.
        let parent = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp/snip-win-recordings");
        let _ = std::fs::remove_dir_all(&parent);
        let named = parent.join("clips");
        let setting = named.to_str().unwrap();
        assert_eq!(recordings_path(setting).unwrap(), named);
        assert!(!parent.exists(), "showing the path must not create it");
        assert_eq!(recordings_folder(setting).unwrap(), named);
        assert!(named.is_dir());
        assert!(recordings_path("clips").is_err());
        assert!(recordings_folder("clips").is_err());
    }

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    /// Exclusive full screen whatever the window, busy only covering its monitor, no other
    /// state ever.
    #[test]
    fn full_screen_apps_by_notification_state() {
        use NotificationState::*;
        for (state, covering, not_covering) in [
            (RunningD3dFullScreen, true, true),
            (Busy, true, false),
            (NotPresent, false, false),
            (PresentationMode, false, false),
            (AcceptsNotifications, false, false),
            (QuietTime, false, false),
            (App, false, false),
            (Other(42), false, false),
            (Unreadable, false, false),
        ] {
            assert_eq!(
                full_screen_from_state(state, true, true),
                covering,
                "{state}"
            );
            assert_eq!(
                full_screen_from_state(state, false, true),
                not_covering,
                "{state}"
            );
            assert!(
                !full_screen_from_state(state, true, false),
                "unverifiable foreground must never report full screen ({state})"
            );
            assert!(
                !full_screen_from_state(state, false, false),
                "unverifiable foreground must never report full screen ({state})"
            );
        }
    }

    #[test]
    fn a_game_is_a_full_screen_app_with_the_pointer_hidden() {
        let check = |state, covers_monitor, pointer_hidden| FullScreenCheck {
            state,
            covers_monitor,
            pointer_hidden,
            pointer_clipped: false,
            non_game_app: false,
            foreground: Some(0x1234),
            monitor: None,
        };
        let busy = NotificationState::Busy;
        let exclusive = NotificationState::RunningD3dFullScreen;
        // Battlefield 6's menu, 2026-11-22: busy, covering, its pointer showing.
        assert!(check(busy, true, false).is_full_screen_app());
        assert!(!check(busy, true, false).is_game());
        assert!(!check(busy, true, false).pointer_locked());
        assert!(check(busy, true, true).is_game());
        assert!(check(busy, true, true).pointer_locked());
        assert!(check(exclusive, false, true).is_game());
        assert!(!check(exclusive, false, false).is_game());
        // A maximised window with the pointer hidden (a video playing) is neither.
        assert!(!check(busy, false, true).is_full_screen_app());
        assert!(!check(busy, false, true).is_game());
        // Unverifiable (null or zero) foreground never binds as a full-screen app or game.
        for fg in [None, Some(0)] {
            let unverified_d3d = FullScreenCheck {
                foreground: fg,
                ..check(exclusive, true, true)
            };
            assert!(!unverified_d3d.is_full_screen_app());
            assert!(!unverified_d3d.is_full_screen_game());
            assert!(!unverified_d3d.is_game());
            let unverified_busy = FullScreenCheck {
                foreground: fg,
                ..check(busy, true, true)
            };
            assert!(!unverified_busy.is_full_screen_app());
            assert!(!unverified_busy.is_full_screen_game());
            assert!(!unverified_busy.is_game());
        }
        // A clipped visible pointer is locked without marking the check as hidden-pointer game.
        let clipped = FullScreenCheck {
            pointer_clipped: true,
            ..check(busy, true, false)
        };
        assert!(clipped.pointer_locked());
        assert!(!clipped.is_game());
    }

    #[test]
    fn the_game_monitor_needs_a_game_and_a_monitor() {
        let m = rect(0, 0, 2560, 1440);
        let exclusive = FullScreenCheck {
            state: NotificationState::RunningD3dFullScreen,
            covers_monitor: false,
            pointer_hidden: true,
            pointer_clipped: false,
            non_game_app: false,
            foreground: Some(0x1234),
            monitor: None,
        };
        assert!(exclusive.is_game());
        assert_eq!(exclusive.game_monitor(), None);
        let busy = FullScreenCheck {
            state: NotificationState::Busy,
            covers_monitor: true,
            pointer_hidden: true,
            pointer_clipped: false,
            non_game_app: false,
            foreground: Some(0x1234),
            monitor: Some(m),
        };
        assert_eq!(busy.game_monitor(), Some(m));
        let f11 = FullScreenCheck {
            pointer_hidden: false,
            ..busy
        };
        assert_eq!(f11.game_monitor(), None);
    }

    #[test]
    fn full_screen_game_includes_game_lobbies_and_rts_but_excludes_browsers() {
        let m = rect(0, 0, 2560, 1440);
        // Valorant lobby or RTS/MOBA: QUNS_BUSY covering monitor, visible cursor, game exe.
        let lobby = FullScreenCheck {
            state: NotificationState::Busy,
            covers_monitor: true,
            pointer_hidden: false,
            pointer_clipped: false,
            non_game_app: false,
            foreground: Some(0x1234),
            monitor: Some(m),
        };
        assert!(lobby.is_full_screen_game());
        // F11 browser: QUNS_BUSY covering monitor, but non_game_app = true.
        let browser = FullScreenCheck {
            non_game_app: true,
            ..lobby
        };
        assert!(browser.is_full_screen_app());
        assert!(!browser.is_full_screen_game());
        // Exclusive D3D full-screen is always a game regardless of exe flag.
        let d3d = FullScreenCheck {
            state: NotificationState::RunningD3dFullScreen,
            covers_monitor: false,
            non_game_app: true,
            ..lobby
        };
        assert!(d3d.is_full_screen_game());
        // Non-covering window is never a full-screen game.
        let windowed = FullScreenCheck {
            covers_monitor: false,
            ..lobby
        };
        assert!(!windowed.is_full_screen_game());

        assert!(!is_non_game_exe(
            r"D:\Riot Games\VALORANT\live\ShooterGame\Binaries\Win64\VALORANT-Win64-Shipping.exe"
        ));
        assert!(!is_non_game_exe(
            r"C:\Riot Games\League of Legends\Game\League of Legends.exe"
        ));
        // Full-screen video, calls, documents and script windows are not games either
        // (backlog 2026-12-10: game mode hid the saved-clip card over one of these).
        for app in [
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files\Google\Chrome\Application\CHROME.EXE",
            r"C:\Users\u\AppData\Local\Programs\Zed\Zed.exe",
            r"C:\Program Files\VideoLAN\VLC\vlc.exe",
            r"C:\Program Files\mpv\mpv.exe",
            r"C:\Users\u\AppData\Local\Microsoft\WindowsApps\ms-teams.exe",
            r"C:\Users\u\AppData\Roaming\Zoom\bin\Zoom.exe",
            r"C:\Users\u\AppData\Local\Discord\app-1.0.9\Discord.exe",
            r"C:\Program Files\Adobe\Acrobat DC\Acrobat\Acrobat.exe",
            r"C:\Program Files\PowerShell\7\pwsh.exe",
            r"C:\Program Files\obs-studio\bin\64bit\obs64.exe",
        ] {
            assert!(is_non_game_exe(app), "{app}");
        }
        assert!(!is_non_game_exe(
            r"D:\SteamLibrary\steamapps\common\Deadlock\game\bin\win64\project8.exe"
        ));
    }

    #[test]
    fn only_a_small_nonempty_clip_traps_the_pointer() {
        let monitor = rect(0, 0, 3840, 2160);
        assert!(clip_traps_pointer(rect(1920, 1080, 1921, 1081), monitor));
        assert!(clip_traps_pointer(
            rect(928, 508, 992, 572),
            rect(0, 0, 1920, 1080)
        ));
        let secondary = rect(2560, 0, 6400, 2160);
        assert!(!clip_traps_pointer(secondary, secondary));
        assert!(!clip_traps_pointer(rect(0, 0, 7680, 2160), monitor));
        assert!(!clip_traps_pointer(rect(0, 0, 0, 0), monitor));
        assert!(!clip_traps_pointer(rect(100, 100, 50, 50), monitor));
    }

    #[test]
    fn covering_means_reaching_every_edge_of_the_monitor() {
        let m = rect(2560, 0, 4480, 1080);
        assert!(covers(m, m));
        // Invisible resize borders reach past the monitor.
        assert!(covers(rect(2552, -8, 4488, 1088), m));
        // Maximised: the taskbar's strip is left out.
        assert!(!covers(rect(2552, -8, 4488, 1040), m));
        assert!(!covers(rect(0, 0, 2560, 1440), m));
    }

    #[test]
    fn states_log_by_their_quns_names() {
        let name = |s| NotificationState::from_quns(s).to_string();
        assert_eq!(name(QUNS_BUSY), "QUNS_BUSY");
        assert_eq!(
            name(QUNS_RUNNING_D3D_FULL_SCREEN),
            "QUNS_RUNNING_D3D_FULL_SCREEN"
        );
        assert_eq!(name(QUERY_USER_NOTIFICATION_STATE(99)), "QUNS(99)");
    }

    #[test]
    fn wide_eq_ignore_ascii_case_matches_nul_terminated_desktop_names() {
        let w = |s: &str| {
            s.encode_utf16()
                .chain(std::iter::once(0))
                .collect::<Vec<_>>()
        };
        assert!(wide_eq_ignore_ascii_case(&w("Default"), b"Default"));
        assert!(wide_eq_ignore_ascii_case(&w("default"), b"Default"));
        assert!(wide_eq_ignore_ascii_case(&w("DEFAULT"), b"Default"));
        assert!(!wide_eq_ignore_ascii_case(&w("Winlogon"), b"Default"));
        assert!(!wide_eq_ignore_ascii_case(&w("Default2"), b"Default"));
        assert!(!wide_eq_ignore_ascii_case(&w("Def"), b"Default"));
        assert!(!wide_eq_ignore_ascii_case(&[0x0144, 0], b"D"));
    }

    #[test]
    fn colorref_decodes_bgr_channels() {
        assert_eq!(colorref_to_rgb(0x00FF_8040), [0x40, 0x80, 0xFF]);
        assert_eq!(colorref_to_rgb(0x0000_0000), [0x00, 0x00, 0x00]);
        assert_eq!(colorref_to_rgb(0x00FF_FFFF), [0xFF, 0xFF, 0xFF]);
    }

    #[test]
    fn monitors_cache_returns_consistent_layout_and_invalidates() {
        let first = monitors().unwrap();
        let second = monitors().unwrap();
        assert_eq!(first, second);
        let epoch_before = MONITORS_EPOCH.load(Ordering::Acquire);
        invalidate_monitors_cache();
        assert!(MONITORS_EPOCH.load(Ordering::Acquire) > epoch_before);
        let third = monitors().unwrap();
        assert_eq!(first, third);
    }

    #[test]
    fn invalidate_monitors_if_changed_handles_display_dpi_and_work_area() {
        let before = MONITORS_EPOCH.load(Ordering::Acquire);
        assert!(invalidate_monitors_if_changed(WM_DISPLAYCHANGE, 0));
        let after_display = MONITORS_EPOCH.load(Ordering::Acquire);
        assert!(after_display > before);

        assert!(invalidate_monitors_if_changed(WM_DPICHANGED, 0));
        let after_dpi = MONITORS_EPOCH.load(Ordering::Acquire);
        assert!(after_dpi > after_display);

        assert!(invalidate_monitors_if_changed(
            WM_SETTINGCHANGE,
            SPI_SETWORKAREA.0 as usize
        ));
        let after_work = MONITORS_EPOCH.load(Ordering::Acquire);
        assert!(after_work > after_dpi);

        assert!(!invalidate_monitors_if_changed(WM_SETTINGCHANGE, 0));
        assert!(!invalidate_monitors_if_changed(0, 0));
        assert_eq!(MONITORS_EPOCH.load(Ordering::Acquire), after_work);
    }

    #[test]
    fn theme_accent_colors_matches_individual_queries() {
        for dark in [false, true] {
            let (bgra, text) = theme_accent_colors(dark);
            assert_eq!(bgra, accent_color_for_theme(dark));
            assert_eq!(text, accent_text_colors_for_theme(dark));
            assert_eq!([bgra[2], bgra[1], bgra[0]], text.tertiary);
        }
    }

    #[test]
    fn fast_is_full_screen_app_agrees_with_full_check() {
        let fast = is_full_screen_app();
        let full = full_screen_game_monitor().is_full_screen_app();
        assert_eq!(fast, full);
    }

    const OVERLAY: isize = 0x1001;
    const GAME: isize = 0x2002;
    const OTHER: isize = 0x3003;

    fn foreground_request(token: ForegroundToken, wparam: usize) -> ForegroundRequest {
        ForegroundRequest {
            hwnd: OVERLAY,
            msg: 0x8000,
            wparam,
            expected_foreground: GAME,
            token,
            reply: ForegroundReplySlot::new(),
            restore_revoke: None,
            over_game: true,
        }
    }

    #[derive(PartialEq, Eq)]
    enum ForegroundStep {
        Attach,
        Backoff(usize),
    }

    struct MockForegroundOps<F> {
        foreground: isize,
        visible: bool,
        set_results: Vec<bool>,
        attach_calls: usize,
        detach_calls: usize,
        set_calls: usize,
        sleeps: usize,
        on_step: F,
    }

    impl<F: FnMut(&mut isize, &mut bool, ForegroundStep)> MockForegroundOps<F> {
        fn new(foreground: isize, set_results: Vec<bool>, on_step: F) -> Self {
            Self {
                foreground,
                visible: true,
                set_results,
                attach_calls: 0,
                detach_calls: 0,
                set_calls: 0,
                sleeps: 0,
                on_step,
            }
        }
    }

    impl<F: FnMut(&mut isize, &mut bool, ForegroundStep)> ForegroundOps for MockForegroundOps<F> {
        fn get_foreground(&mut self) -> isize {
            self.foreground
        }

        fn is_window_visible(&mut self, _hwnd: isize) -> bool {
            self.visible
        }

        fn window_thread(&mut self, hwnd: isize) -> u32 {
            if hwnd == 0 { 0 } else { 42 }
        }

        fn current_thread(&self) -> u32 {
            99
        }

        fn attach_thread_input(&mut self, _from: u32, _to: u32, attach: bool) -> bool {
            if attach {
                self.attach_calls += 1;
                (self.on_step)(
                    &mut self.foreground,
                    &mut self.visible,
                    ForegroundStep::Attach,
                );
            } else {
                self.detach_calls += 1;
            }
            true
        }

        fn set_foreground(&mut self, hwnd: isize) -> bool {
            self.set_calls += 1;
            let ok = self
                .set_results
                .get(self.set_calls - 1)
                .copied()
                .unwrap_or(false);
            if ok {
                self.foreground = hwnd;
            }
            ok
        }

        fn sleep(&mut self, _d: std::time::Duration) {
            self.sleeps += 1;
            (self.on_step)(
                &mut self.foreground,
                &mut self.visible,
                ForegroundStep::Backoff(self.sleeps),
            );
        }
    }

    #[test]
    fn foreground_helper_cancellation_during_backoff_never_switches_foreground() {
        let gate = ForegroundGate::new();
        let req = foreground_request(gate.next_token(), 1);
        let mut ops = MockForegroundOps::new(GAME, vec![false, true], |_, _, step| {
            if step == ForegroundStep::Backoff(1) {
                gate.cancel();
            }
        });
        let outcome = run_foreground_helper_job(&req, &mut ops);
        assert_eq!(ops.attach_calls, 1, "must not attach after cancellation");
        assert_eq!(ops.detach_calls, 1);
        assert_eq!(
            ops.set_calls, 1,
            "must not switch foreground after backoff cancellation"
        );
        assert_eq!(
            ops.foreground, GAME,
            "original foreground must remain untouched"
        );
        assert!(!outcome.set);
        assert!(!outcome.post);
    }

    /// A foreign foreground observed at either step must survive in the reply and prevent restore.
    #[track_caller]
    fn switch_to_other(gate: &ForegroundGate, wparam: usize, when: ForegroundStep) {
        let revoke = RestoreRevoke::new();
        let req = ForegroundRequest {
            restore_revoke: Some(revoke.clone()),
            ..foreground_request(gate.next_token(), wparam)
        };
        let (results, attempts) = match when {
            ForegroundStep::Attach => (vec![true], 0),
            ForegroundStep::Backoff(_) => (vec![false, true], 1),
        };
        let mut ops = MockForegroundOps::new(GAME, results, |fg, _, step| {
            if step == when {
                *fg = OTHER;
            }
        });
        let outcome = run_foreground_helper_job(&req, &mut ops);
        assert_eq!(ops.attach_calls, 1);
        assert_eq!(ops.detach_calls, 1);
        assert_eq!(ops.set_calls, attempts, "must never switch back from OTHER");
        assert_eq!(ops.foreground, OTHER);
        assert!(!outcome.set);
        assert!(outcome.post);
        assert!(
            revoke.is_revoked(),
            "the switch must revoke session restore"
        );
        assert_eq!(outcome.observed_foreground, OTHER);
        assert_eq!(
            req.reply.load(),
            Some(ForegroundReply {
                set: false,
                observed: [GAME, OTHER].into(),
                observed_foreground: OTHER,
            }),
            "the reply must include both observed windows"
        );
    }

    #[test]
    fn foreground_helper_aborts_if_foreground_changes_or_target_hides_during_backoff() {
        let gate = ForegroundGate::new();
        switch_to_other(&gate, 1, ForegroundStep::Backoff(1));

        // Target becomes hidden during backoff: retry must not attach or switch.
        let req = foreground_request(gate.next_token(), 2);
        let mut ops = MockForegroundOps::new(GAME, vec![false, true], |_, vis, step| {
            if step == ForegroundStep::Backoff(1) {
                *vis = false;
            }
        });
        let outcome = run_foreground_helper_job(&req, &mut ops);
        assert_eq!(ops.attach_calls, 1);
        assert_eq!(ops.set_calls, 1);
        assert_eq!(ops.foreground, GAME);
        assert!(!outcome.set);

        // Queued job already cancelled before attempt 0: zero attaches, zero switches.
        let token = gate.next_token();
        gate.cancel();
        let req = foreground_request(token, 3);
        let mut ops = MockForegroundOps::new(GAME, vec![true], |_, _, _| {});
        let outcome = run_foreground_helper_job(&req, &mut ops);
        assert_eq!(ops.attach_calls, 0);
        assert_eq!(ops.set_calls, 0);
        assert!(!outcome.set);
        assert!(!outcome.post);
    }

    #[test]
    fn foreground_helper_rechecks_after_attach_and_always_detaches() {
        // Token cancelled while AttachThreadInput is in flight: never switch, always detach.
        let gate = ForegroundGate::new();
        let req = foreground_request(gate.next_token(), 1);
        let mut ops = MockForegroundOps::new(GAME, vec![true], |_, _, step| {
            if step == ForegroundStep::Attach {
                gate.cancel();
            }
        });
        let outcome = run_foreground_helper_job(&req, &mut ops);
        assert_eq!(ops.attach_calls, 1);
        assert_eq!(ops.detach_calls, 1, "must always detach after abort");
        assert_eq!(
            ops.set_calls, 0,
            "cancelling inside AttachThreadInput must never call SetForegroundWindow"
        );
        assert_eq!(ops.foreground, GAME);
        assert!(!outcome.set);
        assert!(!outcome.post);

        switch_to_other(&ForegroundGate::new(), 2, ForegroundStep::Attach);

        // Target hides inside AttachThreadInput: never switch, always detach.
        let gate = ForegroundGate::new();
        let req = foreground_request(gate.next_token(), 3);
        let mut ops = MockForegroundOps::new(GAME, vec![true], |_, vis, step| {
            if step == ForegroundStep::Attach {
                *vis = false;
            }
        });
        let outcome = run_foreground_helper_job(&req, &mut ops);
        assert_eq!(ops.attach_calls, 1);
        assert_eq!(ops.detach_calls, 1);
        assert_eq!(
            ops.set_calls, 0,
            "hidden target during attach must abort before SetForegroundWindow"
        );
        assert!(!outcome.set);
    }

    #[test]
    fn restore_foreground_helper_respects_cancellation_and_ownership() {
        use std::time::{Duration, Instant};

        struct MockRestoreOps {
            foreground: isize,
            set_calls: usize,
            now: Instant,
        }

        impl RestoreOps for MockRestoreOps {
            fn get_foreground(&mut self) -> isize {
                self.foreground
            }

            fn is_window_restorable(&mut self, _hwnd: isize) -> bool {
                true
            }

            fn set_foreground(&mut self, hwnd: isize) -> bool {
                self.set_calls += 1;
                self.foreground = hwnd;
                true
            }

            fn now(&self) -> Instant {
                self.now
            }
        }

        let t0 = Instant::now();
        let deadline = Some(t0 + Duration::from_millis(80));
        let restore_ops = |foreground| MockRestoreOps {
            foreground,
            set_calls: 0,
            now: t0,
        };
        let make_req = |allow_none_until, token, restore_revoke| RestoreForegroundRequest {
            target: GAME,
            expected_ours: vec![OVERLAY],
            allow_none_until,
            take_generation: 1,
            notify_hwnd: 0,
            msg: 0,
            wparam: 0,
            token,
            reply: RestoreReplySlot::new(),
            restore_revoke,
        };

        // 1. Live token while our overlay still holds foreground -> restores GAME.
        let gate = ForegroundGate::new();
        let req = make_req(None, gate.next_token(), RestoreRevoke::new());
        let mut ops = restore_ops(OVERLAY);
        assert!(run_restore_foreground_job(&req, &mut ops));
        assert_eq!(ops.set_calls, 1);
        assert_eq!(ops.foreground, GAME);
        assert_eq!(
            req.reply.load(),
            Some(RestoreReply {
                restored: true,
                observed: [OVERLAY].into(),
            })
        );

        // 2. Cancelled token (new acquisition or success) -> never steals focus back to GAME.
        let token = gate.next_token();
        gate.cancel();
        let req = make_req(deadline, token, RestoreRevoke::new());
        let mut ops = restore_ops(OVERLAY);
        assert!(!run_restore_foreground_job(&req, &mut ops));
        assert_eq!(ops.set_calls, 0);

        // 3. Another app already holds foreground -> never steals focus from OTHER, records
        //    OTHER in `reply.observed`, and permanently revokes `restore_revoke` so even a
        //    subsequent live null-allowance restore for the same session cannot fire.
        let session_revoke = RestoreRevoke::new();
        let req = make_req(deadline, gate.next_token(), session_revoke.clone());
        let mut ops = restore_ops(OTHER);
        assert!(!run_restore_foreground_job(&req, &mut ops));
        assert_eq!(ops.set_calls, 0);
        assert_eq!(ops.foreground, OTHER);
        assert_eq!(
            req.reply.load(),
            Some(RestoreReply {
                restored: false,
                observed: [OTHER].into(),
            })
        );
        assert!(session_revoke.is_revoked());
        let follow_up_null = make_req(deadline, gate.next_token(), session_revoke);
        ops.foreground = 0;
        ops.now = t0 + Duration::from_millis(20);
        assert!(
            !run_restore_foreground_job(&follow_up_null, &mut ops),
            "worker foreign observation must permanently revoke null-allowance restore"
        );
        assert_eq!(ops.set_calls, 0);

        // 4. Null foreground (0) is allowed ONLY within the bounded `allow_none_until` window:
        //    disallowed when None, disallowed once expired, allowed before expiry.
        let req_disallow = make_req(None, gate.next_token(), RestoreRevoke::new());
        let mut ops = restore_ops(0);
        assert!(!run_restore_foreground_job(&req_disallow, &mut ops));
        assert_eq!(ops.set_calls, 0);

        let req_expired = make_req(deadline, gate.next_token(), RestoreRevoke::new());
        ops.now = t0 + Duration::from_millis(81);
        assert!(
            !run_restore_foreground_job(&req_expired, &mut ops),
            "expired allow_none deadline must not steal an ambiguous later null foreground"
        );
        assert_eq!(ops.set_calls, 0);

        let req_within = make_req(deadline, gate.next_token(), RestoreRevoke::new());
        ops.now = t0 + Duration::from_millis(40);
        assert!(run_restore_foreground_job(&req_within, &mut ops));
        assert_eq!(ops.set_calls, 1);
        assert_eq!(ops.foreground, GAME);
    }

    #[test]
    fn observed_hwnds_and_reply_slot_reuse_and_consume_without_cloning() {
        // 1. ObservedHwnds collapses consecutive duplicates and never drops a foreign HWND
        //    even after exceeding inline capacity.
        let mut obs = ObservedHwnds::new();
        for i in 1..=(ObservedHwnds::CAP as isize + 4) {
            obs.push_dedup(i);
            obs.push_dedup(i);
        }
        assert_eq!(obs.len(), ObservedHwnds::CAP);
        const FOREIGN: isize = 0x9999;
        obs.push_foreign(FOREIGN);
        assert_eq!(obs.len(), ObservedHwnds::CAP);
        assert!(obs.contains(&FOREIGN));

        // 2. ForegroundReplySlot::take consumes the reply; try_reset reuses the Arc when
        //    uniquely owned and refuses while a worker clone is still alive.
        let mut slot = ForegroundReplySlot::new();
        let worker_clone = slot.clone();
        assert!(!slot.is_ready());
        worker_clone.store(ForegroundReply {
            set: true,
            observed: [1, 2].into(),
            observed_foreground: 2,
        });
        assert!(slot.is_ready());
        assert_eq!(slot.inspect(|r| r.observed.len()), Some(2));
        let taken = slot.take().expect("published reply consumed");
        assert_eq!(taken.observed, [1, 2]);
        assert!(!slot.is_ready());
        assert!(slot.load().is_none());
        assert!(
            !slot.try_reset(),
            "must not reset slot while worker clone is alive"
        );
        drop(worker_clone);
        assert!(
            slot.try_reset(),
            "must reuse slot in place once worker clone drops"
        );

        // 3. RestoreReplySlot mirrors consume + in-place reuse.
        let mut rslot = RestoreReplySlot::new();
        let rworker = rslot.clone();
        rworker.store(RestoreReply {
            restored: true,
            observed: [10].into(),
        });
        assert!(rslot.is_ready());
        assert_eq!(rslot.inspect(|r| r.restored), Some(true));
        let rtaken = rslot.take().expect("restore reply consumed");
        assert!(rtaken.restored);
        assert!(!rslot.is_ready());
        assert!(!rslot.try_reset());
        drop(rworker);
        assert!(rslot.try_reset());

        // 4. RestoreRevoke::reset_for_new_session reuses allocation when uniquely owned,
        //    and isolates from an old session's lingering worker clone when shared.
        let mut revoke = RestoreRevoke::new();
        revoke.revoke();
        assert!(revoke.is_revoked());
        let id_before = Arc::as_ptr(&revoke.revoked);
        revoke.reset_for_new_session();
        assert!(!revoke.is_revoked());
        assert_eq!(
            Arc::as_ptr(&revoke.revoked),
            id_before,
            "uniquely owned RestoreRevoke must reset in place with zero allocation"
        );
        let old_worker = revoke.clone();
        revoke.reset_for_new_session();
        assert!(
            !revoke.ptr_eq(&old_worker),
            "shared RestoreRevoke must allocate fresh handle so old worker cannot revoke new session"
        );
        old_worker.revoke();
        assert!(
            !revoke.is_revoked(),
            "old worker revoking its handle must never affect the new session"
        );
    }

    #[test]
    fn desktop_foreground_helper_is_single_shot_without_backoff_or_reply_lock() {
        const DESKTOP_A: isize = 0x2002;
        const DESKTOP_B: isize = 0x3003;

        // 1. Desktop request (`over_game: false`) performs a single-shot switch without
        //    expected_foreground abort, retries, sleeps, or reply-slot writes.
        let gate = ForegroundGate::new();
        let req = ForegroundRequest {
            expected_foreground: DESKTOP_A,
            over_game: false,
            ..foreground_request(gate.next_token(), 1)
        };
        let mut ops = MockForegroundOps::new(DESKTOP_B, vec![true], |_, _, _| {});
        let outcome = run_foreground_helper_job(&req, &mut ops);
        assert!(outcome.set);
        assert!(outcome.post);
        assert_eq!(ops.attach_calls, 1);
        assert_eq!(ops.detach_calls, 1);
        assert_eq!(ops.set_calls, 1);
        assert_eq!(ops.sleeps, 0, "desktop helper must never sleep or retry");
        assert!(
            !req.reply.is_ready(),
            "desktop helper must skip reply-slot locking"
        );

        // 2. Cancelled or hidden desktop request is still fenced cleanly.
        let cancelled = gate.next_token();
        gate.cancel();
        let req_cancelled = ForegroundRequest {
            expected_foreground: DESKTOP_A,
            over_game: false,
            ..foreground_request(cancelled, 2)
        };
        let mut ops = MockForegroundOps::new(DESKTOP_B, vec![true], |_, _, _| {});
        let outcome = run_foreground_helper_job(&req_cancelled, &mut ops);
        assert!(!outcome.set);
        assert!(!outcome.post);
        assert_eq!(ops.set_calls, 0);
    }

    #[test]
    fn foreground_helper_pool_moves_new_jobs_off_stalled_worker_and_reclaims_on_unblock() {
        use std::sync::mpsc;
        use std::time::{Duration, Instant};

        struct StallableTakeOps {
            stall_gate: Arc<(Mutex<(bool, bool)>, Condvar)>,
            fg: Arc<std::sync::atomic::AtomicIsize>,
            entered_tx: Mutex<Option<mpsc::Sender<()>>>,
            stall_once: Arc<AtomicBool>,
        }

        impl TestForegroundOps for StallableTakeOps {
            fn get_foreground(&mut self) -> isize {
                self.fg.load(Ordering::SeqCst)
            }
            fn is_window_visible(&mut self, _hwnd: isize) -> bool {
                true
            }
            fn window_thread(&mut self, hwnd: isize) -> u32 {
                if hwnd == 0 { 0 } else { 42 }
            }
            fn current_thread(&self) -> u32 {
                99
            }
            fn attach_thread_input(&mut self, _from: u32, _to: u32, attach: bool) -> bool {
                if attach && self.stall_once.swap(false, Ordering::SeqCst) {
                    if let Some(tx) = crate::lock(&self.entered_tx).take() {
                        let _ = tx.send(());
                    }
                    let (lock, cv) = &*self.stall_gate;
                    let mut g = crate::lock(lock);
                    g.0 = true;
                    while !g.1 {
                        g = cv.wait(g).unwrap_or_else(|e| e.into_inner());
                    }
                }
                true
            }
            fn set_foreground(&mut self, hwnd: isize) -> bool {
                self.fg.store(hwnd, Ordering::SeqCst);
                true
            }
            fn sleep(&mut self, _d: Duration) {}
        }

        struct DummyRestoreOps;
        impl TestRestoreOps for DummyRestoreOps {
            fn get_foreground(&mut self) -> isize {
                OVERLAY
            }
            fn is_window_restorable(&mut self, _hwnd: isize) -> bool {
                true
            }
            fn set_foreground(&mut self, _hwnd: isize) -> bool {
                true
            }
            fn now(&self) -> Instant {
                Instant::now()
            }
        }

        let stall_gate = Arc::new((Mutex::new((false, false)), Condvar::new()));
        let fg = Arc::new(std::sync::atomic::AtomicIsize::new(GAME));
        let stall_once = Arc::new(AtomicBool::new(true));
        let (entered_tx, entered_rx) = mpsc::channel();
        let entered_tx = Arc::new(Mutex::new(Some(entered_tx)));
        let (posted_tx, posted_rx) = mpsc::channel();
        let posted_tx = Arc::new(Mutex::new(posted_tx));

        let helper = TestForegroundHelper::new(
            Duration::from_millis(250),
            2,
            {
                let stall_gate = Arc::clone(&stall_gate);
                let fg = Arc::clone(&fg);
                let entered_tx = Arc::clone(&entered_tx);
                let stall_once = Arc::clone(&stall_once);
                move || StallableTakeOps {
                    stall_gate: Arc::clone(&stall_gate),
                    fg: Arc::clone(&fg),
                    entered_tx: Mutex::new(crate::lock(&entered_tx).take()),
                    stall_once: Arc::clone(&stall_once),
                }
            },
            || DummyRestoreOps,
            move |hwnd, msg, wparam, set| {
                let _ = crate::lock(&posted_tx).send((hwnd, msg, wparam, set));
            },
        );

        // 1. Job 1 (game) stalls inside AttachThreadInput on worker epoch 1.
        let gate1 = ForegroundGate::new();
        let req1 = ForegroundRequest {
            msg: 0x8001,
            ..foreground_request(gate1.next_token(), 1)
        };
        assert!(helper.enqueue_take(req1));
        entered_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker 1 entered stalled OS call");
        assert_eq!(helper.active_epoch(), 1);
        assert_eq!(helper.retired_workers(), 0);

        // 2. Cancel job 1; enqueue desktop job 2 -> must move to fresh worker epoch 2 and
        //    complete immediately while worker 1 is still blocked.
        gate1.cancel();
        let gate2 = ForegroundGate::new();
        let req2 = ForegroundRequest {
            msg: 0x8001,
            over_game: false,
            ..foreground_request(gate2.next_token(), 2)
        };
        assert!(helper.enqueue_take(req2));
        let post2 = posted_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("desktop job 2 must not queue behind stalled worker 1");
        assert_eq!(post2, (OVERLAY, 0x8001, 2, true));
        assert_eq!(helper.active_epoch(), 2);
        assert_eq!(helper.retired_workers(), 1);

        // 3. Next game job 3 reuses healthy worker epoch 2 immediately (no extra worker).
        fg.store(GAME, Ordering::SeqCst);
        let gate3 = ForegroundGate::new();
        let req3 = ForegroundRequest {
            msg: 0x8001,
            ..foreground_request(gate3.next_token(), 3)
        };
        assert!(helper.enqueue_take(req3));
        let post3 = posted_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("game job 3 must complete on fresh worker 2 while worker 1 stays blocked");
        assert_eq!(post3, (OVERLAY, 0x8001, 3, true));
        assert_eq!(helper.active_epoch(), 2);
        assert_eq!(helper.retired_workers(), 1);

        // 4. Live-token stall past stall_timeout also triggers fresh-worker replacement, and
        //    once `max_retired` (2) is reached, enqueue refuses cleanly rather than spawning
        //    unbounded threads.
        let stall_gate2 = Arc::new((Mutex::new((false, false)), Condvar::new()));
        let stall_once2 = Arc::new(AtomicBool::new(true));
        let (entered2_tx, entered2_rx) = mpsc::channel();
        let entered2_tx = Arc::new(Mutex::new(Some(entered2_tx)));
        let (posted2_tx, posted2_rx) = mpsc::channel();
        let posted2_tx = Arc::new(Mutex::new(posted2_tx));
        let helper2 = TestForegroundHelper::new(
            Duration::from_millis(25),
            1,
            {
                let stall_gate2 = Arc::clone(&stall_gate2);
                let fg = Arc::clone(&fg);
                let entered2_tx = Arc::clone(&entered2_tx);
                let stall_once2 = Arc::clone(&stall_once2);
                move || StallableTakeOps {
                    stall_gate: Arc::clone(&stall_gate2),
                    fg: Arc::clone(&fg),
                    entered_tx: Mutex::new(crate::lock(&entered2_tx).take()),
                    stall_once: Arc::clone(&stall_once2),
                }
            },
            || DummyRestoreOps,
            move |hwnd, msg, wparam, set| {
                let _ = crate::lock(&posted2_tx).send((hwnd, msg, wparam, set));
            },
        );
        fg.store(GAME, Ordering::SeqCst);
        let live_gate = ForegroundGate::new();
        assert!(helper2.enqueue_take(ForegroundRequest {
            msg: 0x8002,
            ..foreground_request(live_gate.next_token(), 10)
        }));
        entered2_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker entered live stall");
        std::thread::sleep(Duration::from_millis(35));
        // Live job 10 hung past 25 ms -> desktop job 11 moves to epoch 2!
        let next_gate = ForegroundGate::new();
        assert!(helper2.enqueue_take(ForegroundRequest {
            msg: 0x8002,
            over_game: false,
            ..foreground_request(next_gate.next_token(), 11)
        }));
        assert_eq!(
            posted2_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            (OVERLAY, 0x8002, 11, true)
        );
        assert_eq!(helper2.active_epoch(), 2);
        assert_eq!(helper2.retired_workers(), 1);
        // Unblock both retired workers and verify retired_workers drops back to 0.
        for g in [&stall_gate, &stall_gate2] {
            let (lock, cv) = &**g;
            let mut st = crate::lock(lock);
            st.1 = true;
            cv.notify_all();
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while (helper.retired_workers() != 0 || helper2.retired_workers() != 0)
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            helper.retired_workers(),
            0,
            "retired stalled worker must exit and release its slot once OS call returns"
        );
        assert_eq!(
            helper2.retired_workers(),
            0,
            "live-stalled retired worker must exit and release its slot once OS call returns"
        );
    }
}
