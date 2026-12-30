//! Facet's static, tasks-only Jump List. Built by Setup, never on a capture
//! or on sign-in. There are deliberately no destinations or recent files.

use std::path::Path;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, PROPERTYKEY};
use windows::Win32::Storage::EnhancedStorage::{PKEY_AppUserModel_ID, PKEY_Title};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize,
};
use windows::Win32::UI::Shell::Common::{IObjectArray, IObjectCollection};
use windows::Win32::UI::Shell::PropertiesSystem::{
    IPropertyStore, PSCoerceToCanonicalValue, SHGetPropertyStoreForWindow,
};
use windows::Win32::UI::Shell::{
    DestinationList, EnumerableObjectCollection, ICustomDestinationList, IShellLinkW, ShellLink,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GUI_INMENUMODE, GUI_POPUPMENUMODE, GUI_SYSTEMMENUMODE, GUITHREADINFO, GetGUIThreadInfo,
};
use windows::core::{HSTRING, Interface, Result};

use crate::notification::APP_ID;
use crate::{animations_enabled, shell_surface_of, wait_for_composition};

/// The only four actions accepted from the taskbar.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Task {
    /// As in the tray.
    Screenshot,
    /// As in the tray, including when a recording is already in progress.
    Recording,
    /// The standalone colour picker.
    Colour,
    /// Opens Settings without flashing Home.
    Settings,
}

impl Task {
    /// Display order.
    pub const ALL: [Self; 4] = [
        Self::Screenshot,
        Self::Recording,
        Self::Colour,
        Self::Settings,
    ];

    /// Command line word after --task.
    pub fn word(self) -> &'static str {
        match self {
            Self::Screenshot => "screenshot",
            Self::Recording => "recording",
            Self::Colour => "colour",
            Self::Settings => "settings",
        }
    }

    /// The displayed action.
    pub fn title(self) -> &'static str {
        match self {
            Self::Screenshot => "New screenshot",
            Self::Recording => "New recording",
            Self::Colour => "Pick a colour",
            Self::Settings => "Settings",
        }
    }

    /// Segoe Fluent Icons, as in the tray and Settings.
    pub fn glyph(self) -> &'static str {
        match self {
            Self::Screenshot => "\u{E722}",
            Self::Recording => "\u{E714}",
            Self::Colour => "\u{EF3C}",
            Self::Settings => "\u{E713}",
        }
    }

    /// Recognise only the complete argument list.
    pub fn parse(args: &[String]) -> Option<Self> {
        let [flag, word] = args else { return None };
        Self::ALL
            .into_iter()
            .find(|t| flag == "--task" && word == t.word())
    }

    /// Name of the per-user, multi-resolution icon installed for this link.
    pub fn icon(self) -> String {
        format!("{}.ico", self.word())
    }
}

fn property(store: &IPropertyStore, key: &PROPERTYKEY, value: &str) -> Result<()> {
    let mut prop = PROPVARIANT::from(value);
    // SAFETY: prop owns its string. Convert the BSTR to the key's canonical
    // type before SetValue copies it. Both references outlive the calls.
    unsafe {
        PSCoerceToCanonicalValue(key, &mut prop)?;
        store.SetValue(key, &prop)
    }
}

/// Keep with a visible Home, editor or player. Drop before destroying the HWND.
pub struct WindowId(IPropertyStore);

impl WindowId {
    /// Group just this window with the installed shortcut. Hidden Core and
    /// capture windows never need to contact the taskbar.
    pub fn attach(hwnd: isize) -> Result<Self> {
        // SAFETY: the shell validates the HWND and returns an owned interface.
        let store = unsafe { SHGetPropertyStoreForWindow(HWND(hwnd as *mut _))? };
        property(&store, &PKEY_AppUserModel_ID, APP_ID)?;
        Ok(Self(store))
    }
}

impl Drop for WindowId {
    fn drop(&mut self) {
        // SAFETY: VT_EMPTY releases the property on the window's own store.
        let _ = unsafe {
            self.0
                .SetValue(&PKEY_AppUserModel_ID, &PROPVARIANT::default())
        };
    }
}

fn with_list(run: impl FnOnce(&ICustomDestinationList) -> Result<()>) -> Result<()> {
    // SAFETY: Setup's short-lived command runs on its own thread. Match only
    // successful calls, after dropping all interfaces on that thread.
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()? };
    struct Sta;
    impl Drop for Sta {
        fn drop(&mut self) {
            // SAFETY: matched by the successful initialization above.
            unsafe { CoUninitialize() };
        }
    }
    let _sta = Sta;
    // SAFETY: no aggregation. The projected interface determines the IID.
    let list = unsafe { CoCreateInstance(&DestinationList, None, CLSCTX_INPROC_SERVER)? };
    run(&list)
}

fn link(exe: &Path, icons: &Path, task: Task) -> Result<IShellLinkW> {
    // SAFETY: these are owned interfaces in the setup STA. All strings
    // are NUL-terminated for the duration of the setters, which copy them.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(exe))?;
        link.SetArguments(&HSTRING::from(format!("--task {}", task.word())))?;
        link.SetIconLocation(&HSTRING::from(icons.join(task.icon()).as_path()), 0)?;
        link.SetDescription(&HSTRING::from(task.title()))?;
        let props: IPropertyStore = link.cast()?;
        property(&props, &PKEY_Title, task.title())?;
        props.Commit()?;
        Ok(link)
    }
}

/// Publish once after Setup has installed all four icons. Commit the
/// complete list or abort, leaving the previous version intact.
pub fn install(exe: &Path, icons: &Path) -> Result<()> {
    with_list(|list| {
        // SAFETY: all interfaces are live in this STA and count is writable.
        // SetAppID precedes BeginList. We add tasks only, never destinations.
        unsafe {
            let tasks: IObjectCollection =
                CoCreateInstance(&EnumerableObjectCollection, None, CLSCTX_INPROC_SERVER)?;
            for task in Task::ALL {
                tasks.AddObject(&link(exe, icons, task)?)?;
            }
            list.SetAppID(&HSTRING::from(APP_ID))?;
            let mut count = 0;
            let _: IObjectArray = list.BeginList(&mut count)?;
            let result = list.AddUserTasks(&tasks).and_then(|()| list.CommitList());
            if result.is_err() {
                let _ = list.AbortList();
            }
            result
        }
    })
}

/// Remove only Facet's list, never on update.
pub fn uninstall() -> Result<()> {
    with_list(|list| {
        // SAFETY: the explicit ID belongs to the installed Start shortcut.
        unsafe { list.DeleteList(&HSTRING::from(APP_ID)) }
    })
}

fn menu_gone() -> bool {
    let mut info = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: zero requests the foreground thread. The writable structure
    // has the size required by GetGUIThreadInfo. No window text is read.
    unsafe { GetGUIThreadInfo(0, &mut info) }.is_ok()
        && info.flags.0 & (GUI_INMENUMODE | GUI_SYSTEMMENUMODE | GUI_POPUPMENUMODE).0 == 0
        && shell_surface_of(info.hwndActive.0 as isize).is_none()
}

/// Call only in the task launch, before handing off to Core. An ordinary
/// capture must never see this delay. No synthetic Escape or setting changes.
pub fn wait_for_menu() -> Result<()> {
    let start = Instant::now();
    if animations_enabled() {
        std::thread::sleep(Duration::from_millis(200));
    }
    if settled(
        || start.elapsed(),
        menu_gone,
        wait_for_composition,
        || {
            std::thread::sleep(Duration::from_millis(16));
        },
    ) {
        Ok(())
    } else {
        Err(windows::Win32::Foundation::E_ABORT.into())
    }
}

fn settled(
    mut elapsed: impl FnMut() -> Duration,
    mut gone: impl FnMut() -> bool,
    mut compose: impl FnMut() -> bool,
    mut wait: impl FnMut(),
) -> bool {
    while elapsed() < Duration::from_secs(1) {
        if gone() && compose() && gone() {
            return true;
        }
        wait();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn only_task_links_round_trip() {
        assert_eq!(
            Task::ALL.map(Task::title),
            [
                "New screenshot",
                "New recording",
                "Pick a colour",
                "Settings"
            ]
        );
        for task in Task::ALL {
            let mut args = vec!["--task".into(), task.word().into()];
            assert_eq!(Task::parse(&args), Some(task));
            args.push("extra".into());
            assert_eq!(Task::parse(&args), None);
        }
        assert_eq!(Task::parse(&["--task".into(), "quit".into()]), None);
    }

    #[test]
    fn wait_through_a_reappearing_menu_and_fail_closed_when_stuck() {
        let time = Cell::new(Duration::ZERO);
        let mut probes = [false, true, false, true, true].into_iter();
        let wait = || time.set(time.get() + Duration::from_millis(100));
        assert!(settled(
            || time.get(),
            || probes.next().unwrap_or(false),
            || true,
            wait
        ));
        assert_eq!(time.get(), Duration::from_millis(200));
        assert!(!settled(|| time.get(), || true, || false, wait));
        assert_eq!(time.get(), Duration::from_secs(1));
    }
}
