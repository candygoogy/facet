//! Narrator for the small windows Facet draws itself, without a UI Automation provider:
//! Windows' dynamic annotation of a window's client object (`IAccPropServices`, as the tray
//! menu and the Recording toolbar describe theirs) and its live-region event.
//!
//! [`describe`] gives the client object a name, an MSAA role and state flags, and can tell
//! Narrator so with a WinEvent. [`announce`] makes the client object a live region whose
//! name is the sentence to say, then raises `EVENT_OBJECT_LIVEREGIONCHANGED`; UI Automation
//! turns that into its LiveRegionChanged event and Narrator reads the name. This is the
//! route Microsoft gives for plain Win32 windows; `UiaRaiseNotificationEvent` needs a
//! provider of our own, which a `WS_POPUP` window must also expose through `WM_GETOBJECT`
//! with the Window pattern.
//!
//! Each thread keeps its own service, joining a single-threaded COM apartment unless
//! already in one. The tray prepares it before the first menu opens. Other windows can
//! check [`clients_listening`] before describing themselves.

use crate::system::wide;
use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
    CoInitializeEx,
};
use windows::Win32::System::Variant::{VARIANT, VT_I4};
use windows::Win32::UI::Accessibility::{
    Assertive, CLSID_AccPropServices, IAccPropServices, LiveSetting_Property_GUID, NotifyWinEvent,
    PROPID_ACC_KEYBOARDSHORTCUT, PROPID_ACC_NAME, PROPID_ACC_ROLE, PROPID_ACC_STATE, Polite,
    UiaClientsAreListening,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CHILDID_SELF, EVENT_OBJECT_LIVEREGIONCHANGED, OBJID_CLIENT,
};
use windows::core::PCWSTR;

/// What a window's client object is, for Narrator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Description<'a> {
    /// The name read out.
    pub name: &'a str,
    /// `Some("")` clears a previous shortcut. `None` leaves the property untouched.
    pub keys: Option<&'a str>,
    /// `ROLE_SYSTEM_*`.
    pub role: u32,
    /// `STATE_SYSTEM_*` flags.
    pub state: u32,
}

/// How an announcement takes its turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Urgency {
    /// After what Narrator is saying (a card that appeared on its own).
    Polite,
    /// At once, over what it is saying (the answer to something the user just did).
    Assertive,
}

/// Whether any UI Automation client (Narrator, among others) listens for events: without
/// one, nothing needs telling.
pub fn clients_listening() -> bool {
    // SAFETY: plain call, no arguments.
    unsafe { UiaClientsAreListening() }.as_bool()
}

/// Creates the annotation service ahead of the first menu and reports whether it is available.
pub fn prepare() -> bool {
    service().is_some()
}

/// Describes `hwnd`'s client object as `d`; with `event` (an `EVENT_OBJECT_*`), tells
/// clients so. Nothing happens if the annotation service cannot be made.
pub fn describe(hwnd: HWND, d: &Description<'_>, event: Option<u32>) {
    let Some(service) = service() else {
        return;
    };
    let client = OBJID_CLIENT.0 as u32;
    let name = wide(d.name);
    let keys = d.keys.map(wide);
    // SAFETY: the caller's own window. The calls copy the NUL-terminated strings.
    // The VARIANTs hold plain integers.
    unsafe {
        let _ = service.SetHwndPropStr(
            hwnd,
            client,
            CHILDID_SELF,
            PROPID_ACC_NAME,
            PCWSTR(name.as_ptr()),
        );
        if let Some(keys) = keys {
            let _ = service.SetHwndPropStr(
                hwnd,
                client,
                CHILDID_SELF,
                PROPID_ACC_KEYBOARDSHORTCUT,
                PCWSTR(keys.as_ptr()),
            );
        }
        let _ = service.SetHwndProp(hwnd, client, CHILDID_SELF, PROPID_ACC_ROLE, &int(d.role));
        let _ = service.SetHwndProp(hwnd, client, CHILDID_SELF, PROPID_ACC_STATE, &int(d.state));
    }
    if let Some(event) = event {
        notify(hwnd, event);
    }
}

/// Has Narrator say `text` about `hwnd` (shown): its client object becomes a live region
/// named `text`. The name stays until the next [`describe`] or announcement; it cannot be
/// put back at once, as Narrator reads it after the event, from its own process. Returns
/// whether it was told: `false` with no client listening, or no annotation service.
pub fn announce(hwnd: HWND, text: &str, urgency: Urgency) -> bool {
    if text.is_empty() || !clients_listening() {
        return false;
    }
    let Some(service) = service() else {
        return false;
    };
    let client = OBJID_CLIENT.0 as u32;
    let name = wide(text);
    let live = match urgency {
        Urgency::Polite => Polite,
        Urgency::Assertive => Assertive,
    };
    // SAFETY: the caller's own window; the string is NUL-terminated and copied by the
    // call; the VARIANT holds a plain integer.
    let set = unsafe {
        let _ = service.SetHwndPropStr(
            hwnd,
            client,
            CHILDID_SELF,
            PROPID_ACC_NAME,
            PCWSTR(name.as_ptr()),
        );
        service.SetHwndProp(
            hwnd,
            client,
            CHILDID_SELF,
            LiveSetting_Property_GUID,
            &int(live.0 as u32),
        )
    };
    if let Err(e) = set {
        tracing::warn!("announce: no live region: {e}");
        return false;
    }
    notify(hwnd, EVENT_OBJECT_LIVEREGIONCHANGED);
    true
}

/// Raises the WinEvent `event` about `hwnd`'s client object.
pub fn notify(hwnd: HWND, event: u32) {
    // SAFETY: plain call about the caller's own window.
    unsafe { NotifyWinEvent(event, hwnd, OBJID_CLIENT.0, CHILDID_SELF as i32) };
}

/// A VARIANT holding `v` as a 4-byte integer.
fn int(v: u32) -> VARIANT {
    let mut var = VARIANT::default();
    // SAFETY: writing the plain fields of a zeroed VARIANT; it holds no pointer.
    unsafe {
        let inner = &mut *var.Anonymous.Anonymous;
        inner.vt = VT_I4;
        inner.Anonymous.lVal = v as i32;
    }
    var
}

thread_local! {
    /// This thread's annotation service: not tried yet, or made (or refused).
    static SERVICE: RefCell<Option<Option<Rc<IAccPropServices>>>> = const { RefCell::new(None) };
}

/// This thread's annotation service, made on first use.
fn service() -> Option<Rc<IAccPropServices>> {
    SERVICE.with_borrow_mut(|s| {
        s.get_or_insert_with(|| {
            // SAFETY: plain call; an apartment already there (either kind) is kept.
            let _ =
                unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
            // SAFETY: plain creation of a system COM object.
            unsafe { CoCreateInstance(&CLSID_AccPropServices, None, CLSCTX_INPROC_SERVER) }
                .map_err(|e| tracing::warn!("announce: no accessibility annotations: {e}"))
                .ok()
                .map(Rc::new)
        })
        .clone()
    })
}
