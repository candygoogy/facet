//! The Windows notification after a capture.
//!
//! Windows shows a notification for a program that is not packaged only when a Start menu
//! shortcut carries the program's app ID ([`APP_ID`], set on `snip.lnk` by the installer).
//! A click reaches the program through a COM class whose CLSID the shortcut also carries
//! ([`ACTIVATOR_CLSID`], `System.AppUserModel.ToastActivatorCLSID`): while Core runs it has
//! the class registered ([`Toasts::register_activator`]) and Windows calls it; when Core is
//! not running, Windows starts the program registered for the class
//! (`HKCU\Software\Classes\CLSID\{...}\LocalServer32`, written here through the [`Journal`])
//! with [`TOAST_ACTIVATED_ARG`], and calls the class once Core has registered it.
//!
//! The registry value goes through the journal, so switching to the corner card (or
//! uninstalling) puts back exactly what was there, and the keys snip created go once empty.

use std::mem::ManuallyDrop;
use std::path::Path;
use std::sync::Arc;

use windows::Data::Xml::Dom::XmlDocument;
use windows::Foundation::TypedEventHandler;
use windows::UI::Notifications::{
    NotificationSetting, ToastDismissalReason, ToastDismissedEventArgs, ToastFailedEventArgs,
    ToastNotification, ToastNotificationManager, ToastNotifier,
};
use windows::Win32::Foundation::{CLASS_E_NOAGGREGATION, E_POINTER};
use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, COINIT_MULTITHREADED, CoInitializeEx, CoRegisterClassObject,
    CoRevokeClassObject, CoUninitialize, IClassFactory, IClassFactory_Impl, REGCLS_MULTIPLEUSE,
};
use windows::Win32::UI::Notifications::{
    INotificationActivationCallback, INotificationActivationCallback_Impl,
    NOTIFICATION_USER_INPUT_DATA,
};
use windows::core::{BOOL, GUID, HSTRING, IUnknown, Interface, PCWSTR, Ref, implement};

use crate::{Journal, Store, WinError};

/// Facet's app ID: the installer's `AppUserModelID` on the Start menu shortcut
/// (`installer/snip.iss`, `#define AppUserModelID`). The two must match.
pub const APP_ID: &str = "Facet.Capture";
/// The app ID the copy named snip showed its notifications under: they are cleared once,
/// after the journal is taken over ([`clear_legacy_history`]).
pub const LEGACY_APP_ID: &str = "snip.Capture";

/// The CLSID of snip's notification activator, as the installer writes it on the shortcut
/// (`installer/snip.iss`, `#define ToastActivatorCLSID`, without braces). Never change it:
/// shortcuts already installed carry it.
pub const ACTIVATOR_CLSID: GUID = GUID::from_u128(0x03240d39_c68c_440e_973a_e2e941704e6b);
/// [`ACTIVATOR_CLSID`] as the registry writes it.
pub const ACTIVATOR_CLSID_TEXT: &str = "{03240D39-C68C-440E-973A-E2E941704E6B}";

/// The argument Windows starts snip with for a click while Core is not running (the
/// registered command line carries it; COM adds `-Embedding`).
pub const TOAST_ACTIVATED_ARG: &str = "-ToastActivated";
/// The argument COM adds when it starts a local server.
pub const EMBEDDING_ARG: &str = "-Embedding";

/// The group every notification of snip is shown in; the tag names the capture.
const GROUP: &str = "captures";

const CLASS: &str = r"HKCU\Software\Classes\CLSID\{03240D39-C68C-440E-973A-E2E941704E6B}";
const SERVER: &str =
    r"HKCU\Software\Classes\CLSID\{03240D39-C68C-440E-973A-E2E941704E6B}\LocalServer32";

/// The keys snip creates, deepest first: each goes once it is empty after switching off.
/// `Software\Classes\CLSID` itself is Windows' own and stays.
const OWN_KEYS: [&str; 2] = [SERVER, CLASS];

/// The journal id of the activator's command line.
const SERVER_ID: &str = "notification-activator";

/// The ids of the journal entries the notification owns.
pub fn journal_ids() -> impl Iterator<Item = &'static str> {
    [SERVER_ID].into_iter()
}

/// Every (journal id, key, value) the notification writes, for
/// [`crate::legacy::reconcile`].
pub(crate) fn targets() -> impl Iterator<Item = (&'static str, &'static str, &'static str)> {
    [(SERVER_ID, SERVER, "")].into_iter()
}

/// The command line Windows runs for a click while Core is not running.
fn server_command(exe: &str) -> String {
    format!("\"{exe}\" {TOAST_ACTIVATED_ARG}")
}

/// What the notification touches, for the registry snapshot: the value it writes and the
/// keys it creates.
pub(crate) fn footprint(fp: &mut crate::Footprint) {
    fp.value(SERVER, "");
    for key in OWN_KEYS {
        fp.key(key);
    }
}

/// Registers snip (at `exe`) as the program Windows starts for a click on its notification,
/// through `journal`. A value that already holds its data is left alone. If it fails,
/// what was written is put back.
pub fn enable(journal: &mut Journal, store: &mut dyn Store, exe: &str) -> Result<(), String> {
    let data = server_command(exe);
    let recorded = journal.recorded(SERVER_ID).is_some();
    if recorded && store.read(SERVER, "").as_deref() == Some(data.as_str()) {
        return Ok(());
    }
    if let Err(err) = journal.change(store, SERVER_ID, SERVER, "", Some(&data)) {
        let _ = disable(journal, store);
        return Err(err.to_string());
    }
    Ok(())
}

/// Puts back every value [`enable`] wrote and removes the keys it created once they are
/// empty.
pub fn disable(journal: &mut Journal, store: &mut dyn Store) -> Result<(), String> {
    let mut first_error = None;
    for id in journal_ids() {
        if let Err(err) = journal.restore(store, id) {
            first_error.get_or_insert(err);
        }
    }
    remove_empty_keys(store);
    first_error.map_or(Ok(()), |e| Err(e.to_string()))
}

pub(crate) fn remove_empty_keys(store: &mut dyn Store) {
    for key in OWN_KEYS {
        store.remove_empty_key(key);
    }
}

/// Whether snip's activator is registered (its command line is there).
pub fn is_registered(store: &dyn Store) -> bool {
    store.read(SERVER, "").is_some()
}

// ---------- The notification's text ----------

/// What one notification says and does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToastText<'a> {
    /// What a click on the notification's body hands to the activator.
    pub launch: &'a str,
    /// The first line, in bold.
    pub title: &'a str,
    /// The second line; empty for none (the title is then the whole message).
    pub message: &'a str,
    /// The picture file and its description, shown across the top (`placement="hero"`:
    /// Windows crops it to 2:1, so it is made 2:1).
    pub image: Option<(&'a Path, &'a str)>,
    /// The buttons: each one's label and what a click on it hands to the activator.
    pub buttons: &'a [(&'a str, &'a str)],
}

/// The toast XML of `t` (Windows' toast schema, `ToastGeneric`): every click comes to the
/// running program (`activationType="foreground"`), and the notification makes no sound
/// (snip plays its own capture sound, by its own setting). Pure.
pub fn toast_xml(t: &ToastText<'_>) -> String {
    let mut x = String::with_capacity(512);
    x.push_str(r#"<toast activationType="foreground" launch=""#);
    x.push_str(&escape(t.launch));
    x.push_str(r#""><visual><binding template="ToastGeneric">"#);
    if let Some((path, alt)) = t.image {
        x.push_str(r#"<image placement="hero" src=""#);
        x.push_str(&escape(&file_uri(path)));
        x.push_str(r#"" alt=""#);
        x.push_str(&escape(alt));
        x.push_str(r#""/>"#);
    }
    x.push_str("<text>");
    x.push_str(&escape(t.title));
    x.push_str("</text>");
    if !t.message.is_empty() {
        x.push_str("<text>");
        x.push_str(&escape(t.message));
        x.push_str("</text>");
    }
    x.push_str("</binding></visual>");
    if !t.buttons.is_empty() {
        x.push_str("<actions>");
        for (label, arguments) in t.buttons {
            x.push_str(r#"<action activationType="foreground" content=""#);
            x.push_str(&escape(label));
            x.push_str(r#"" arguments=""#);
            x.push_str(&escape(arguments));
            x.push_str(r#""/>"#);
        }
        x.push_str("</actions>");
    }
    x.push_str(r#"<audio silent="true"/></toast>"#);
    x
}

/// `s` with the five characters XML gives a meaning escaped, for text and attributes.
fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

/// A `file:///` address of the absolute path `path`: forward slashes, and every byte other
/// than letters, digits, `-._~/:` percent-encoded (UTF-8). A `\\?\` prefix is dropped.
pub fn file_uri(path: &Path) -> String {
    let text = path.to_string_lossy();
    let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
    let mut out = String::from("file:///");
    for b in text.bytes() {
        match b {
            b'\\' => out.push('/'),
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' | b':' => {
                out.push(char::from(b))
            }
            b => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Windows' answer to "would a notification show now?" (`SHQueryUserNotificationState`):
/// [`ACCEPTS_NOTIFICATIONS`] when it would, another state while a full-screen program or a
/// presentation is in front, or in quiet hours; `None` when the call fails.
pub fn user_notification_state() -> Option<i32> {
    // SAFETY: plain call with no arguments.
    unsafe { windows::Win32::UI::Shell::SHQueryUserNotificationState() }
        .ok()
        .map(|s| s.0)
}

/// [`user_notification_state`] when notifications show (`QUNS_ACCEPTS_NOTIFICATIONS`).
pub const ACCEPTS_NOTIFICATIONS: i32 = windows::Win32::UI::Shell::QUNS_ACCEPTS_NOTIFICATIONS.0;

/// How long Windows keeps a notification's banner on screen before it goes to the
/// notification centre: the "Dismiss notifications after this amount of time" setting
/// (`SPI_GETMESSAGEDURATION`, in seconds; 5 unless changed). `None` when it cannot be read.
pub fn banner_seconds() -> Option<u32> {
    use windows::Win32::UI::WindowsAndMessaging::{
        SPI_GETMESSAGEDURATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
    };
    let mut seconds: u32 = 0;
    // SAFETY: SPI_GETMESSAGEDURATION writes one ULONG to the pointer, which is valid.
    unsafe {
        SystemParametersInfoW(
            SPI_GETMESSAGEDURATION,
            0,
            Some((&raw mut seconds).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    }
    .ok()
    .map(|()| seconds)
}

// ---------- Showing, and the clicks ----------

/// What a click on a notification hands over: the arguments of the part clicked (the
/// `launch` of the body, or a button's `arguments`). Called on a COM thread.
pub type ClickSink = Arc<dyn Fn(String) + Send + Sync>;

/// snip's notifications on this thread: the notifier for [`APP_ID`], and the activator
/// class while it is registered. Made on a thread of its own, which it joins to COM's
/// multithreaded apartment until dropped; clicks arrive on COM's threads.
pub struct Toasts {
    /// Released by hand in Drop, before COM is left.
    notifier: ManuallyDrop<ToastNotifier>,
    app_id: HSTRING,
    group: HSTRING,
    activator: Option<u32>,
    com: bool,
}

/// A notification [`Toasts::show_kept`] showed, for [`Toasts::hide`]. A COM object: dropped
/// on the thread of its [`Toasts`], before them.
pub struct Shown(ToastNotification);

/// Windows may accept a notification and then fail to display it. Only a
/// user cancellation is a dismissal. A banner timeout leaves the entry in
/// the notification centre.
pub type ToastEnded = Arc<dyn Fn(bool) + Send + Sync>;

/// Removes the notifications the copy named snip left in the notification centre
/// ([`LEGACY_APP_ID`]): their shortcut is gone and their pictures moved. On a thread of its
/// own, joined to COM's multithreaded apartment, so the caller never waits for it.
pub fn clear_legacy_history() {
    let _ = std::thread::Builder::new()
        .name("snip-legacy-toasts".into())
        .spawn(|| {
            // SAFETY: plain call; balanced by CoUninitialize below when it succeeded.
            let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
            let _ = ToastNotificationManager::History()
                .and_then(|h| h.ClearWithId(&HSTRING::from(LEGACY_APP_ID)));
            if com {
                // SAFETY: matches the successful CoInitializeEx above, on this thread; every
                // COM object made here is released already.
                unsafe { CoUninitialize() };
            }
        });
}

impl Toasts {
    /// Joins the calling thread to COM's multithreaded apartment and makes the notifier.
    pub fn start() -> Result<Toasts, WinError> {
        // SAFETY: plain call; balanced by CoUninitialize in Drop when it succeeded.
        let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
        let app_id = HSTRING::from(APP_ID);
        match ToastNotificationManager::CreateToastNotifierWithId(&app_id) {
            Ok(notifier) => Ok(Toasts {
                notifier: ManuallyDrop::new(notifier),
                app_id,
                group: HSTRING::from(GROUP),
                activator: None,
                com,
            }),
            Err(e) => {
                if com {
                    // SAFETY: matches the successful CoInitializeEx above, on this thread.
                    unsafe { CoUninitialize() };
                }
                Err(WinError::from_win("notifications: make the notifier", &e))
            }
        }
    }

    /// Registers the activator class with COM for this process, so a click on a
    /// notification calls `on_click`. Once; a second call does nothing.
    pub fn register_activator(&mut self, on_click: ClickSink) -> Result<(), WinError> {
        if self.activator.is_some() {
            return Ok(());
        }
        let factory: IClassFactory = ActivatorFactory { on_click }.into();
        let unknown: IUnknown = factory
            .cast()
            .map_err(|e| WinError::from_win("notifications: the activator", &e))?;
        // SAFETY: the CLSID is a static; COM keeps its own reference to the factory until
        // CoRevokeClassObject in Drop.
        let cookie = unsafe {
            CoRegisterClassObject(
                &ACTIVATOR_CLSID,
                &unknown,
                CLSCTX_LOCAL_SERVER,
                REGCLS_MULTIPLEUSE,
            )
        }
        .map_err(|e| WinError::from_win("notifications: CoRegisterClassObject", &e))?;
        self.activator = Some(cookie);
        Ok(())
    }

    /// Shows the notification `xml` ([`toast_xml`]) for the capture `tag`, replacing one
    /// with the same tag, if `last`, asked right before, says so. Returns once Windows has
    /// taken it, and whether it was given it.
    /// Windows takes a notification it won't show (Facet's turned off in Settings, or all
    /// of them, or by policy) without an error, so it is asked first: an error then lets
    /// the caller show the corner card instead.
    pub fn show(
        &self,
        xml: &str,
        tag: &str,
        last: impl FnOnce() -> bool,
    ) -> Result<bool, WinError> {
        Ok(self.show_kept(xml, tag, last, None)?.is_some())
    }

    /// [`Toasts::show`], handing back the notification shown, so its banner can be taken off
    /// the screen later ([`Toasts::hide`]). Drop it on this thread, before the [`Toasts`].
    pub fn show_kept(
        &self,
        xml: &str,
        tag: &str,
        last: impl FnOnce() -> bool,
        ended: Option<ToastEnded>,
    ) -> Result<Option<Shown>, WinError> {
        if let Ok(setting) = self.notifier.Setting()
            && setting != NotificationSetting::Enabled
        {
            return Err(WinError::new(
                "notifications: turned off in Windows",
                setting.0,
            ));
        }
        let doc = XmlDocument::new().map_err(|e| WinError::from_win("notifications: xml", &e))?;
        doc.LoadXml(&HSTRING::from(xml))
            .map_err(|e| WinError::from_win("notifications: LoadXml", &e))?;
        let toast = ToastNotification::CreateToastNotification(&doc)
            .map_err(|e| WinError::from_win("notifications: make the toast", &e))?;
        toast
            .SetTag(&HSTRING::from(tag))
            .and_then(|()| toast.SetGroup(&self.group))
            .map_err(|e| WinError::from_win("notifications: tag", &e))?;
        if let Some(ended) = ended {
            let failed = Arc::clone(&ended);
            toast
                .Failed(
                    &TypedEventHandler::<ToastNotification, ToastFailedEventArgs>::new(
                        move |_, _| {
                            failed(false);
                            Ok(())
                        },
                    ),
                )
                .map_err(|e| WinError::from_win("notifications: watch failure", &e))?;
            toast
                .Dismissed(&TypedEventHandler::<
                    ToastNotification,
                    ToastDismissedEventArgs,
                >::new(move |_, args| {
                    if let Some(args) = args.as_ref() {
                        match args.Reason()? {
                            ToastDismissalReason::UserCanceled => ended(true),
                            ToastDismissalReason::ApplicationHidden => ended(false),
                            _ => {}
                        }
                    }
                    Ok(())
                }))
                .map_err(|e| WinError::from_win("notifications: watch dismissal", &e))?;
        }
        if !last() {
            return Ok(None);
        }
        self.notifier
            .Show(&toast)
            .map_err(|e| WinError::from_win("notifications: Show", &e))?;
        Ok(Some(Shown(toast)))
    }

    /// Takes the banner of `shown` off the screen (`ToastNotifier.Hide`: "Removes the
    /// specified toast notification from the screen"; only on Windows Phone does it also
    /// leave the notification centre), so it no longer covers a capture's overlay, which it
    /// would: Windows shows banners above every topmost window.
    pub fn hide(&self, shown: &Shown) -> Result<(), WinError> {
        self.notifier
            .Hide(&shown.0)
            .map_err(|e| WinError::from_win("notifications: Hide", &e))
    }

    /// Removes the notification of the capture `tag` from the screen and the notification
    /// centre.
    pub fn remove(&self, tag: &str) -> Result<(), WinError> {
        ToastNotificationManager::History()
            .and_then(|h| h.RemoveGroupedTagWithId(&HSTRING::from(tag), &self.group, &self.app_id))
            .map_err(|e| WinError::from_win("notifications: remove", &e))
    }

    /// How many of snip's notifications the notification centre holds (tests and logs).
    pub fn in_centre(&self) -> Result<u32, WinError> {
        ToastNotificationManager::History()
            .and_then(|h| h.GetHistoryWithId(&self.app_id))
            .and_then(|list| list.Size())
            .map_err(|e| WinError::from_win("notifications: history", &e))
    }

    /// Removes every notification of snip from the notification centre.
    pub fn clear(&self) -> Result<(), WinError> {
        ToastNotificationManager::History()
            .and_then(|h| h.ClearWithId(&self.app_id))
            .map_err(|e| WinError::from_win("notifications: clear", &e))
    }
}

impl Drop for Toasts {
    fn drop(&mut self) {
        if let Some(cookie) = self.activator.take() {
            // SAFETY: the cookie CoRegisterClassObject gave, revoked once.
            let _ = unsafe { CoRevokeClassObject(cookie) };
        }
        // The notifier is a COM object: released while COM is still joined, or the release
        // after CoUninitialize touches freed memory (seen 2026-11-29: an access violation
        // as the process ended).
        // SAFETY: dropped once, here; the field is never used after.
        unsafe { ManuallyDrop::drop(&mut self.notifier) };
        if self.com {
            // SAFETY: matches the successful CoInitializeEx of `start`. Toasts is not Send,
            // so this runs on that same thread.
            unsafe { CoUninitialize() };
        }
    }
}

/// The class factory COM asks for an activator.
#[implement(IClassFactory)]
struct ActivatorFactory {
    on_click: ClickSink,
}

impl IClassFactory_Impl for ActivatorFactory_Impl {
    fn CreateInstance(
        &self,
        outer: Ref<IUnknown>,
        riid: *const GUID,
        object: *mut *mut core::ffi::c_void,
    ) -> windows::core::Result<()> {
        if object.is_null() || riid.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: COM hands a valid out pointer, checked for null above.
        unsafe { *object = core::ptr::null_mut() };
        if !outer.is_null() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let activator: INotificationActivationCallback = Activator {
            on_click: Arc::clone(&self.on_click),
        }
        .into();
        // SAFETY: `riid` and `object` are COM's, checked for null above.
        unsafe { activator.query(riid, object) }.ok()
    }

    fn LockServer(&self, _lock: BOOL) -> windows::core::Result<()> {
        Ok(())
    }
}

/// What Windows calls for a click on a notification.
#[implement(INotificationActivationCallback)]
struct Activator {
    on_click: ClickSink,
}

impl INotificationActivationCallback_Impl for Activator_Impl {
    fn Activate(
        &self,
        _app_id: &PCWSTR,
        invoked_args: &PCWSTR,
        _data: *const NOTIFICATION_USER_INPUT_DATA,
        _count: u32,
    ) -> windows::core::Result<()> {
        let args = if invoked_args.is_null() {
            String::new()
        } else {
            // SAFETY: a NUL-terminated string from Windows, valid for this call, not null.
            unsafe { invoked_args.to_string() }.unwrap_or_default()
        };
        (self.on_click)(args);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    const EXE: &str = r"D:\Tools\snip\snip.exe";

    #[derive(Debug, Clone, Default, PartialEq)]
    struct FakeStore(BTreeMap<(String, String), String>);

    impl Store for FakeStore {
        fn read(&self, key: &str, value: &str) -> Option<String> {
            self.0.get(&(key.to_owned(), value.to_owned())).cloned()
        }
        fn write(&mut self, key: &str, value: &str, data: Option<&str>) {
            let k = (key.to_owned(), value.to_owned());
            match data {
                Some(d) => self.0.insert(k, d.to_owned()),
                None => self.0.remove(&k),
            };
        }
    }

    struct TempJournal(PathBuf);

    impl TempJournal {
        fn new(test: &str) -> Self {
            let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/tmp")
                .join(format!(
                    "snip-win-notification-{}-{test}",
                    std::process::id()
                ));
            let _ = std::fs::remove_dir_all(&dir);
            TempJournal(dir.join("journal.toml"))
        }
    }

    impl Drop for TempJournal {
        fn drop(&mut self) {
            if let Some(dir) = self.0.parent() {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    }

    #[test]
    fn the_clsid_constant_and_its_text_agree() {
        assert_eq!(
            format!("{{{ACTIVATOR_CLSID:?}}}"),
            ACTIVATOR_CLSID_TEXT,
            "GUID's Debug form is upper-case hex with dashes"
        );
        assert!(SERVER.contains(ACTIVATOR_CLSID_TEXT) && CLASS.contains(ACTIVATOR_CLSID_TEXT));
    }

    #[test]
    fn the_installer_carries_the_same_app_id_and_clsid() {
        let iss = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../installer/snip.iss"),
        )
        .unwrap();
        assert!(iss.contains(&format!("#define AppUserModelID \"{APP_ID}\"")));
        let bare = ACTIVATOR_CLSID_TEXT.trim_matches(['{', '}']);
        assert!(iss.contains(&format!("#define ToastActivatorCLSID \"{bare}\"")));
    }

    #[test]
    fn enable_then_disable_leaves_the_store_as_it_was() {
        let file = TempJournal::new("round-trip");
        let mut store = FakeStore::default();
        store.write(
            r"HKCU\Software\Classes\CLSID\{00000000-0000-0000-0000-000000000001}",
            "",
            Some("another program's class"),
        );
        let start = store.clone();
        let mut journal = Journal::open(&file.0).unwrap();
        enable(&mut journal, &mut store, EXE).unwrap();
        assert!(is_registered(&store));
        assert_eq!(
            store.read(SERVER, "").as_deref(),
            Some(r#""D:\Tools\snip\snip.exe" -ToastActivated"#)
        );
        assert_eq!(journal.pending(), vec![SERVER_ID.to_owned()]);
        // Core starting again changes nothing.
        let enabled = store.clone();
        enable(&mut journal, &mut store, EXE).unwrap();
        assert_eq!(store, enabled);
        disable(&mut journal, &mut store).unwrap();
        assert_eq!(store, start);
        assert!(journal.pending().is_empty());
        assert!(!is_registered(&store));
    }

    #[test]
    fn the_toast_has_both_lines_the_picture_and_the_button() {
        let path = Path::new(r"C:\Users\A B\AppData\Local\snip\notifications\1-7.png");
        let xml = toast_xml(&ToastText {
            launch: "open:abc:7",
            title: "Screenshot copied to clipboard",
            message: "Automatic save is turned off.",
            image: Some((path, "Captured screen area")),
            buttons: &[("Mark up", "open:abc:7")],
        });
        assert_eq!(
            xml,
            "<toast activationType=\"foreground\" launch=\"open:abc:7\"><visual>\
             <binding template=\"ToastGeneric\"><image placement=\"hero\" \
             src=\"file:///C:/Users/A%20B/AppData/Local/snip/notifications/1-7.png\" \
             alt=\"Captured screen area\"/><text>Screenshot copied to clipboard</text>\
             <text>Automatic save is turned off.</text></binding></visual><actions><action activationType=\"foreground\" \
             content=\"Mark up\" arguments=\"open:abc:7\"/></actions>\
             <audio silent=\"true\"/></toast>"
        );
    }

    #[test]
    fn text_is_escaped_and_no_message_or_buttons_means_neither_is_written() {
        let xml = toast_xml(&ToastText {
            launch: "a&b",
            title: "<Tom's \"pic\">",
            message: "",
            image: None,
            buttons: &[],
        });
        assert!(xml.contains("launch=\"a&amp;b\""));
        assert!(xml.contains("<text>&lt;Tom&apos;s &quot;pic&quot;&gt;</text></binding>"));
        assert!(!xml.contains("<actions>") && !xml.contains("<image"));
        assert_eq!(
            xml.matches("<text>").count(),
            1,
            "no empty second line: {xml}"
        );
    }

    #[test]
    fn file_addresses_encode_what_a_uri_cannot_hold() {
        assert_eq!(
            file_uri(Path::new(r"\\?\D:\x y\é#%.png")),
            "file:///D:/x%20y/%C3%A9%23%25.png"
        );
    }
}
