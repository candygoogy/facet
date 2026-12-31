//! The tray icon's menu window: snip's own acrylic menu ([`snip_render::tray_menu`]), in
//! place of Windows' classic menu.
//!
//! A transient window ([`snip_render::window::transient`]: Windows' material behind it,
//! made once and kept hidden in a [`HostSlot`] between uses, [`TrayMenuWindow::prepare`])
//! that, unlike the card and the toast, takes the foreground when it opens, so the
//! keyboard reaches it (Up, Down, Home, End, Tab, Enter, Space, Esc) and it closes when the
//! user clicks elsewhere (it loses the activation). The tray's window took the foreground first, as
//! Windows asks of a notification-area menu.
//!
//! It opens as a command menu does (fading in and sliding [`FLYOUT_SLIDE_DIP`] from the
//! icon's side over [`COMMAND_MENU_OPEN`], the windows' menus' 167 ms) and closes over
//! [`CLOSE`]; the motion only fades and moves the window ([`Placement`]). A capture picked
//! from it closes it at once, so nothing of it stays over the overlay.
//!
//! The same window serves a pin's right-click menu ([`TrayMenuContent::pin_opacity`]): it
//! opens at the pointer, below and to the right of it where there is room, and its opacity
//! row is a slider that follows a drag or the arrow keys, the menu staying open.
//!
//! Narrator: the window's client object is annotated (Microsoft Active Accessibility's
//! dynamic annotation, `IAccPropServices`) as the row that is lit: its name, its role (a
//! menu item, or a check box for the shortcuts' switch with its state), its keys; each
//! change of the lit row is a focus event, and the menu's opening and closing are
//! Windows' menu-popup events.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use snip_geometry::{Point, Rect};
use snip_render::contrast::accent_for_theme as accent_color_for_theme;
use snip_render::{
    BUTTON_BLEND, CLOSE, COMMAND_MENU_OPEN, ControlState, FLYOUT_SLIDE_DIP, Image, Looks,
    MOVING_FADE, Renderer, ScalarBlend, Surface, SwitchLook, SwitchMotion, TrayItem, TrayKey,
    TrayMenu, TrayMenuContent, TrayMenuView, TrayResponse, accelerate, decelerate, paint_tray_menu,
    pin_opacity_thumb_state, place_tray_menu, row_pace, tray_menu,
};
use snip_settings::Settings;
use snip_win::{WinError, animations_enabled, is_dark_mode};
use tracing::{info, warn};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
    CoInitializeEx,
};
use windows::Win32::System::Variant::{VARIANT, VT_I4};
use windows::Win32::UI::Accessibility::{
    CLSID_AccPropServices, IAccPropServices, NotifyWinEvent, PROPID_ACC_KEYBOARDSHORTCUT,
    PROPID_ACC_NAME, PROPID_ACC_ROLE, PROPID_ACC_STATE, ROLE_SYSTEM_CHECKBUTTON,
    ROLE_SYSTEM_MENUITEM, ROLE_SYSTEM_MENUPOPUP,
};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetCapture, ReleaseCapture, SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT,
    TrackMouseEvent, VIRTUAL_KEY, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LBUTTON, VK_LEFT,
    VK_MBUTTON, VK_RBUTTON, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CHILDID_SELF, DefWindowProcW, EVENT_OBJECT_FOCUS, EVENT_OBJECT_STATECHANGE,
    EVENT_SYSTEM_MENUPOPUPEND, EVENT_SYSTEM_MENUPOPUPSTART, GWL_EXSTYLE, GWLP_USERDATA,
    GetCursorPos, GetForegroundWindow, GetWindowLongPtrW, GetWindowRect, KillTimer, MA_ACTIVATE,
    OBJID_CLIENT, STATE_SYSTEM_CHECKED, STATE_SYSTEM_FOCUSED, SetForegroundWindow, SetTimer,
    SetWindowLongPtrW, WA_INACTIVE, WM_ACTIVATE, WM_CLOSE, WM_DESTROY, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_NCDESTROY, WM_PAINT, WM_RBUTTONDOWN,
    WM_RBUTTONUP, WM_SETTINGCHANGE, WM_SYSKEYDOWN, WM_TIMER, WS_EX_NOACTIVATE,
};
use windows::core::{PCWSTR, w};

use crate::win_input::{client_point, key_down};
use snip_render::window::transient::{self, Frame, Host, HostSlot, Phase, Placement};

/// The window class.
const CLASS: PCWSTR = w!("snip.traymenu");
/// The window's name.
const NAME: PCWSTR = w!("Facet menu");
/// The window's name as a pin's menu.
const PIN_NAME: PCWSTR = w!("Pin menu");
/// MSAA's `STATE_SYSTEM_FOCUSABLE` (oleacc.h), which the crate has only under another type.
const STATE_SYSTEM_FOCUSABLE: u32 = 0x0010_0000;
/// The timer of [`poll_unactivated`], and how often it looks: often enough to see the
/// button held during an ordinary click.
const UNACTIVATED_POLL: usize = 0x534D;
const UNACTIVATED_POLL_MS: u32 = 30;
/// The menu's content for `settings` while Core is `paused`: the switch, Text extractor
/// with text recognition on, and each item's keys while snip has them (PrtScn for a
/// screenshot when only it is snip's and it opens the overlay), and New recording while
/// recording is on, as Home's New options have them. Pin from clipboard is not offered here:
/// the menu offers it as it opens, while Pin to screen is on and the clipboard holds a
/// picture.
pub(crate) fn menu_content(settings: &Settings, paused: bool) -> TrayMenuContent {
    let keys = settings.shortcuts.menu_keys();
    TrayMenuContent {
        paused,
        recording: settings.recording_offered(),
        text_extractor: settings.text.enabled,
        screenshot_keys: keys.screenshot,
        record_keys: keys.record,
        text_keys: keys.text,
        pin_clipboard: false,
        pin_clipboard_keys: keys.pin_clipboard,
        pins: 0,
        pin_opacity: None,
        click_through: 0,
        restore: false,
        hidden_pins: 0,
    }
}

/// The menu's frame in `phase` at `now`: it slides `slide` DIPs (positive: from below) into
/// place over [`COMMAND_MENU_OPEN`] on [`decelerate`] and back over [`CLOSE`] on
/// [`accelerate`], fading evenly over [`MOVING_FADE`] both ways. With Windows' "Animation
/// effects" off (`animate` false) it is there, or gone, at once.
fn menu_frame(phase: Phase, now: Instant, animate: bool, slide: f32) -> Frame {
    let progress = |start: Instant, span: Duration| {
        (now.saturating_duration_since(start).as_secs_f32() / span.as_secs_f32()).min(1.0)
    };
    match phase {
        Phase::Shown => Frame {
            opacity: 1.0,
            offset: 0.0,
            done: false,
        },
        Phase::Entering { .. } if !animate => Frame {
            opacity: 1.0,
            offset: 0.0,
            done: true,
        },
        Phase::Leaving { .. } if !animate => Frame {
            opacity: 0.0,
            offset: slide,
            done: true,
        },
        Phase::Entering { start, .. } => {
            let t = progress(start, COMMAND_MENU_OPEN);
            let opacity = progress(start, MOVING_FADE);
            let land = snip_geometry::design::motion::FLYOUT_LAND_DIP;
            let left = (slide.abs() - (slide.abs() + land) * decelerate(t)).max(0.0);
            Frame {
                opacity,
                offset: slide.signum() * left,
                done: left == 0.0 && opacity == 1.0,
            }
        }
        Phase::Leaving {
            start,
            from_opacity,
            from_offset,
        } => {
            let t = progress(start, CLOSE);
            let e = accelerate(t);
            let fade = progress(start, MOVING_FADE);
            Frame {
                opacity: from_opacity * (1.0 - fade),
                offset: from_offset + (slide - from_offset) * e,
                // Faded out, it is gone: the slide can no longer be seen.
                done: t >= 1.0 || fade >= 1.0,
            }
        }
    }
}

/// The app's icon at 32 DIPs for one device and scale: as it is, and paler for the paused
/// menu (a greyed icon).
struct Icons {
    device: usize,
    scale: u32,
    normal: Image,
    paused: Image,
}

thread_local! {
    static ICONS: RefCell<Option<Rc<Icons>>> = const { RefCell::new(None) };
}

/// The app's icons for `renderer` at `scale`, made once per device and scale; `None`
/// without an icon (a test program).
fn icons(renderer: &Renderer, scale: u32) -> Option<Rc<Icons>> {
    let device = windows::core::Interface::as_raw(&renderer.device()) as usize;
    if let Some(i) = ICONS.with_borrow(Clone::clone)
        && i.device == device
        && i.scale == scale
    {
        return Some(i);
    }
    let side = u32::try_from(snip_geometry::dip_to_px(32.0, scale)).ok()?;
    let bitmap = snip_win::app_icon_bitmap(side)?;
    let mut pale = bitmap.clone();
    // As the tray icon while paused.
    snip_win::pale_icon_pixels(&mut pale.bgra, true);
    let made = Rc::new(Icons {
        device,
        scale,
        normal: renderer.image(&bitmap).ok()?,
        paused: renderer.image(&pale).ok()?,
    });
    ICONS.with_borrow_mut(|i| *i = Some(Rc::clone(&made)));
    Some(made)
}

/// Lets go of the icons and, with them, of their graphics device. Left to the end of the
/// process, they go after Windows has ended the other threads, and the graphics driver's
/// own can be among them: releasing the device then crashed on its software one.
pub(crate) fn drop_icons() {
    ICONS.set(None);
}

/// Keeps icons as an opened menu does, and says whether they are still there.
#[cfg(test)]
pub(crate) fn keep_test_icons(renderer: &Renderer) -> impl Fn() -> bool + use<> {
    let image = || {
        let pixel = snip_geometry::Size { w: 1, h: 1 };
        renderer.image(&snip_geometry::Bitmap::new(pixel)).unwrap()
    };
    let made = Rc::new(Icons {
        device: 0,
        scale: 100,
        normal: image(),
        paused: image(),
    });
    let kept = Rc::downgrade(&made);
    ICONS.set(Some(made));
    move || kept.strong_count() != 0
}

/// What Narrator is told about the menu.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Described {
    /// Nothing lit: the menu itself.
    Menu,
    /// A menu item, its keys as `Win+Shift+S`.
    Item(String, String),
    /// The shortcuts' switch, on or off.
    Switch(bool),
}

/// The annotations of the window's client object for Narrator.
struct Annotations {
    service: IAccPropServices,
    /// The menu's own name: "Facet", or "Pin menu".
    menu_name: String,
}

impl Annotations {
    /// The annotation service, on this thread (Core's UI thread). COM is joined here as a
    /// single-threaded apartment, as the save dialog on this thread joins it, and never
    /// left: the thread lives as long as Core. `None` when COM cannot give the service.
    fn new() -> Option<Annotations> {
        // SAFETY: plain call; an apartment already there (either kind) is kept as it is.
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        // SAFETY: plain creation of a system COM object.
        let service =
            unsafe { CoCreateInstance(&CLSID_AccPropServices, None, CLSCTX_INPROC_SERVER) }
                .map_err(|e| warn!("tray menu: no accessibility annotations: {e}"))
                .ok()?;
        Some(Annotations {
            service,
            menu_name: "Facet".into(),
        })
    }

    /// Describes `hwnd`'s client object as `what`; with `event`, tells Narrator so.
    fn describe(&self, hwnd: HWND, what: &Described, event: Option<u32>) {
        let (name, role, state, keys) = match what {
            Described::Menu => (
                self.menu_name.clone(),
                ROLE_SYSTEM_MENUPOPUP,
                0,
                String::new(),
            ),
            Described::Item(label, keys) => (
                label.clone(),
                ROLE_SYSTEM_MENUITEM,
                STATE_SYSTEM_FOCUSED | STATE_SYSTEM_FOCUSABLE,
                keys.clone(),
            ),
            Described::Switch(on) => (
                "Shortcuts".to_string(),
                ROLE_SYSTEM_CHECKBUTTON,
                STATE_SYSTEM_FOCUSED
                    | STATE_SYSTEM_FOCUSABLE
                    | if *on { STATE_SYSTEM_CHECKED } else { 0 },
                String::new(),
            ),
        };
        let client = OBJID_CLIENT.0 as u32;
        let name = wide(&name);
        let keys = wide(&keys);
        // SAFETY: our window; the strings are NUL-terminated and copied by the calls; the
        // VARIANTs hold plain integers.
        unsafe {
            let _ = self.service.SetHwndPropStr(
                hwnd,
                client,
                CHILDID_SELF,
                PROPID_ACC_NAME,
                PCWSTR(name.as_ptr()),
            );
            let _ = self.service.SetHwndPropStr(
                hwnd,
                client,
                CHILDID_SELF,
                PROPID_ACC_KEYBOARDSHORTCUT,
                PCWSTR(keys.as_ptr()),
            );
            let _ =
                self.service
                    .SetHwndProp(hwnd, client, CHILDID_SELF, PROPID_ACC_ROLE, &int(role));
            let _ =
                self.service
                    .SetHwndProp(hwnd, client, CHILDID_SELF, PROPID_ACC_STATE, &int(state));
        }
        if let Some(event) = event {
            // SAFETY: plain call about our own window.
            unsafe { NotifyWinEvent(event, hwnd, OBJID_CLIENT.0, CHILDID_SELF as i32) };
        }
    }
}

/// `s` as a NUL-terminated UTF-16 string.
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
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
    static ANNOTATIONS: RefCell<Option<Option<Rc<Annotations>>>> = const { RefCell::new(None) };
}

/// This thread's annotation service, made on first use.
fn annotations() -> Option<Rc<Annotations>> {
    ANNOTATIONS.with_borrow_mut(|a| {
        a.get_or_insert_with(|| Annotations::new().map(Rc::new))
            .clone()
    })
}

/// The state the window procedure changes.
struct Inner {
    host: Option<Host>,
    /// Painting failed: the window is destroyed rather than kept.
    broken: bool,
    menu: TrayMenu,
    dark: bool,
    accent: [u8; 4],
    surface: Surface,
    icons: Option<Rc<Icons>>,
    /// Top-left of the window at rest, on the virtual desktop, and the scale there.
    origin: Point,
    scale: u32,
    /// Where it slides from and back to, DIPs (positive: below).
    slide: f32,
    opacity: f32,
    offset: f32,
    placed: Placement,
    phase: Phase,
    animate: bool,
    stale: bool,
    /// The rows' looks: lit at once, fading out ([`row_pace`]).
    looks: Looks<TrayItem, ControlState>,
    /// The switch's and the opacity slider's own motion.
    parts: MenuParts,
    /// It has had the activation: losing it closes the menu.
    active: bool,
    /// Windows refused it the foreground: the window in front as it opened, watched by
    /// [`poll_unactivated`] until the menu has the activation.
    unactivated_foreground: Option<isize>,
    /// `TrackMouseEvent` will say when the pointer leaves.
    tracking: bool,
    /// What Narrator was last told.
    described: Described,
    /// Skips vblank waits during synthetic-clock tests (`Target::present_immediate`).
    #[cfg(test)]
    present_immediate: bool,
}

impl Inner {
    fn parts_at(&mut self, now: Instant) -> (SwitchLook, f32) {
        self.parts
            .at(&self.menu, !self.menu.content.paused, now, self.animate)
    }

    fn set_enabled(&mut self, on: bool) {
        if self.animate == on {
            return;
        }
        self.animate = on;
        self.looks.set_enabled(on);
        if !on {
            self.parts.knob.settle();
            self.parts.thumb.settle();
            self.stale = true;
        }
    }

    /// Whether a row, the switch or the thumb still moves at `now`.
    fn moving(&self, now: Instant) -> bool {
        self.looks.running(now) || self.parts.running(now, self.animate)
    }

    /// Start at the change itself, even if the next paint has to wait.
    fn slide_switch(&mut self, now: Instant) {
        self.parts_at(now);
        self.stale = true;
    }

    /// Starts the leave, unless it has started.
    fn leave(&mut self) {
        if matches!(self.phase, Phase::Leaving { .. }) {
            return;
        }
        self.phase = Phase::Leaving {
            start: Instant::now(),
            from_opacity: self.opacity,
            from_offset: self.offset,
        };
        if self.menu.dragging
            && let Some(host) = &self.host
        {
            // SAFETY: Esc can close a pin menu mid-drag. Release only this window's capture.
            unsafe {
                if GetCapture() == host.hwnd() {
                    let _ = ReleaseCapture();
                }
            }
        }
    }

    /// What Narrator should be told now.
    fn description(&self) -> Described {
        match self.menu.highlight {
            None => Described::Menu,
            Some(TrayItem::Shortcuts) => Described::Switch(!self.menu.content.paused),
            Some(TrayItem::PinOpacity) => Described::Item(
                format!(
                    "Opacity, {} percent",
                    self.menu.content.pin_opacity.unwrap_or(100)
                ),
                String::new(),
            ),
            Some(item) => Described::Item(
                self.menu.label(item).into_owned(),
                self.menu.keys(item).join("+"),
            ),
        }
    }
}

struct Shared {
    inner: RefCell<Inner>,
    /// A row was picked, with the pin menu's opacity then.
    on_pick: Box<dyn Fn(TrayItem, Option<u8>)>,
    slot: HostSlot,
    hwnd: Cell<Option<HWND>>,
    /// The menu has ended: nothing more happens.
    done: Cell<bool>,
    a11y: Option<Rc<Annotations>>,
}

/// The open tray menu. Dropping it closes the window at once.
///
/// It belongs to the thread that opened it, which must run a message loop and, while
/// [`TrayMenuWindow::frame_waits`] gives `Some`, call [`TrayMenuWindow::on_frame`].
pub struct TrayMenuWindow {
    shared: Rc<Shared>,
    /// The menu this one opened over, finishing its leave under it
    /// ([`TrayMenuWindow::over`]).
    under: RefCell<Option<Box<TrayMenuWindow>>>,
}

/// Makes a hidden menu window at `rect` that may take the foreground.
fn new_host(renderer: &Renderer, rect: Rect) -> Result<Host, WinError> {
    let host = Host::new(renderer, CLASS, NAME, Some(wndproc), rect, false)?;
    // A transient window never takes the activation; this one does, to get the keys.
    // SAFETY: our window, on this thread; only its extended style changes.
    unsafe {
        let style = GetWindowLongPtrW(host.hwnd(), GWL_EXSTYLE);
        SetWindowLongPtrW(
            host.hwnd(),
            GWL_EXSTYLE,
            style & !(WS_EX_NOACTIVATE.0 as isize),
        );
    }
    Ok(host)
}

impl TrayMenuWindow {
    /// Makes the menu's window ahead of its first opening, hidden, sized for the menu at
    /// the primary monitor's scale, and paints a menu into it once, so the first opening
    /// makes no window, swap chain, text layout or icon. Leaves it in `slot`. The
    /// accessibility annotation service ([`annotations`]) is made here too, for the tray and
    /// pin menus alike: made at the first opening, it cost that click 0.8 to 2.2 ms.
    pub(crate) fn prepare(
        renderer: &Renderer,
        slot: &HostSlot,
        settings: &Settings,
    ) -> Result<(), WinError> {
        drop(annotations());
        if slot.borrow().is_some() {
            return Ok(());
        }
        let (work, scale) = transient::primary_work_area()?;
        let mut content = menu_content(settings, false);
        content.text_extractor = true;
        let menu = tray_menu(content, scale);
        let rect = Rect {
            left: work.left,
            top: work.top,
            right: work.left + menu.size.w as i32,
            bottom: work.top + menu.size.h as i32,
        };
        let mut host = new_host(renderer, rect)?;
        let icons = icons(renderer, scale);
        let dark = is_dark_mode();
        if let Some(target) = host.target_mut() {
            let mut p = target.begin()?;
            p.clear([0, 0, 0, 0]);
            for paused in [false, true] {
                let mut m = menu.clone();
                m.content.paused = paused;
                m.highlight = Some(TrayItem::NewScreenshot);
                paint_tray_menu(
                    &mut p,
                    &TrayMenuView {
                        menu: &m,
                        dark,
                        accent: accent_color_for_theme(dark),
                        surface: Surface::System,
                        icon: icons.as_ref().map(|i| &i.normal),
                        switch: 1.0,
                        line: 1.0,
                        knob: None,
                        thumb: None,
                        fades: &[],
                    },
                );
            }
            p.finish()?;
        }
        *slot.borrow_mut() = Some(host);
        Ok(())
    }

    /// Opens the menu of `content` for a click at `at` on the tray icon at `icon`, with the
    /// window waiting in `slot` (or a new one), and gives it the foreground. `on_pick` runs
    /// on this thread for each row picked, with the pin menu's opacity then: the switch or
    /// the opacity row (the menu stays open; its [`TrayMenuContent::paused`] has turned
    /// over, or its opacity changed) or a command (the menu closes). A pin's menu
    /// ([`TrayMenuContent::pin_opacity`]) opens at `at`, the pointer, with no icon.
    pub(crate) fn open(
        renderer: &Renderer,
        slot: &HostSlot,
        at: Point,
        icon: Option<Rect>,
        content: TrayMenuContent,
        on_pick: impl Fn(TrayItem, Option<u8>) + 'static,
    ) -> Result<TrayMenuWindow, WinError> {
        let pin = content.pin_opacity.is_some();
        let name = if pin { PIN_NAME } else { NAME };
        let near = icon.unwrap_or(Rect {
            left: at.x,
            top: at.y,
            right: at.x + 1,
            bottom: at.y + 1,
        });
        let (work, scale) = transient::work_area_for(near)?;
        let paused = content.paused;
        let menu = tray_menu(content, scale);
        let (rect, above) = if pin {
            place_at_pointer(at, menu.size, work)
        } else {
            place_tray_menu(at, icon, menu.size, work, scale)
        };
        let animate = animations_enabled();
        let slide = if above {
            FLYOUT_SLIDE_DIP
        } else {
            -FLYOUT_SLIDE_DIP
        };
        let now = Instant::now();
        let phase = Phase::Entering {
            start: now,
            from_opacity: 0.0,
            from_offset: slide,
        };
        let first = menu_frame(phase, now, animate, slide);
        let placed = Placement::of(&first, rect.top, scale);
        let dark = is_dark_mode();
        let mut host = Host::take_or_new(slot, renderer, |r| new_host(r, rect))?;
        let surface = host.place(
            rect.translate(0, placed.y - rect.top),
            first.opacity,
            name,
            dark,
        )?;
        let hwnd = host.hwnd();
        let thumb_dip = thumb_centre(&menu);
        let shared = Rc::new(Shared {
            inner: RefCell::new(Inner {
                host: Some(host),
                broken: false,
                menu,
                dark,
                accent: accent_color_for_theme(dark),
                surface,
                icons: icons(renderer, scale),
                origin: Point {
                    x: rect.left,
                    y: rect.top,
                },
                scale,
                slide,
                opacity: first.opacity,
                offset: first.offset,
                placed,
                phase: if first.done { Phase::Shown } else { phase },
                animate,
                stale: false,
                looks: Looks::new(animate, row_pace),
                parts: MenuParts::new(!paused, thumb_dip),
                active: false,
                unactivated_foreground: None,
                tracking: false,
                described: Described::Menu,
                #[cfg(test)]
                present_immediate: false,
            }),
            on_pick: Box::new(on_pick),
            slot: Rc::clone(slot),
            hwnd: Cell::new(Some(hwnd)),
            done: Cell::new(false),
            a11y: annotations().map(|a| {
                Rc::new(Annotations {
                    service: a.service.clone(),
                    menu_name: if pin { "Pin menu" } else { "Facet" }.into(),
                })
            }),
        });
        // The window holds one reference until the menu ends ([`detach`]).
        let raw = Rc::into_raw(Rc::clone(&shared));
        // SAFETY: our window, on this thread; `raw` stays valid until `detach` (or
        // WM_NCDESTROY) takes it back.
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize) };
        let window = TrayMenuWindow {
            shared,
            under: RefCell::new(None),
        };
        if let Ok(mut inner) = window.shared.inner.try_borrow_mut() {
            // On error, dropping `window` hides the window and destroys it.
            paint(&mut inner, Instant::now())?;
        }
        if let Some(a) = &window.shared.a11y {
            a.describe(hwnd, &Described::Menu, None);
        }
        transient::show(hwnd);
        // SAFETY: our window, on this thread; this thread has the foreground (the tray's
        // window took it), so it may hand it on.
        unsafe {
            let _ = SetForegroundWindow(hwnd);
            let _ = SetFocus(Some(hwnd));
        }
        // SAFETY: a plain query.
        let foreground = unsafe { GetForegroundWindow() };
        if foreground != hwnd {
            // The documented fallback for a menu without the activation: watch for a click
            // elsewhere, as losing the activation would have told.
            warn!(
                "tray menu: could not take the foreground; keys miss it, clicks elsewhere are watched"
            );
            if let Ok(mut inner) = window.shared.inner.try_borrow_mut() {
                inner.unactivated_foreground = Some(foreground.0 as isize);
            }
            // SAFETY: our window, on this thread; the timer goes with `finish` or the poll.
            unsafe { SetTimer(Some(hwnd), UNACTIVATED_POLL, UNACTIVATED_POLL_MS, None) };
        }
        if let Some(a) = &window.shared.a11y {
            // SAFETY: plain call about our own window.
            unsafe {
                NotifyWinEvent(
                    EVENT_SYSTEM_MENUPOPUPSTART,
                    hwnd,
                    OBJID_CLIENT.0,
                    CHILDID_SELF as i32,
                );
            }
            a.describe(hwnd, &Described::Menu, None);
        }
        if let Ok(mut inner) = window.shared.inner.try_borrow_mut() {
            // Once more at the first frame now that it shows (a flip-model swap chain may
            // show nothing presented while hidden), and the motion counts from now.
            inner.stale = true;
            if inner.phase.moving() {
                inner.phase = Phase::Entering {
                    start: Instant::now(),
                    from_opacity: 0.0,
                    from_offset: slide,
                };
            }
        }
        info!(scale, above, pin, "tray menu: open");
        Ok(window)
    }

    /// Starts the menu's leave, unless it has started (as a picked row does): it fades out
    /// over [`CLOSE`] and ends by itself in [`TrayMenuWindow::on_frame`].
    pub fn leave(&self) {
        if let Ok(mut inner) = self.shared.inner.try_borrow_mut() {
            inner.leave();
        }
    }

    /// Opened over `old`, the menu that showed until now (a right-click again while it
    /// showed): `old` plays its leave under this one, rather than going at once, and ends by
    /// itself in [`TrayMenuWindow::on_frame`].
    pub(crate) fn over(&self, old: TrayMenuWindow) {
        old.leave();
        self.under.replace(Some(Box::new(old)));
    }

    /// Whether the window is still there, or the one it opened over still leaves.
    pub fn is_open(&self) -> bool {
        self.shared.hwnd.get().is_some()
            || self.under.borrow().as_ref().is_some_and(|m| m.is_open())
    }

    /// The shortcuts were paused or resumed (from anywhere): the switch and the keys follow.
    pub fn set_paused(&self, paused: bool) {
        let Ok(mut inner) = self.shared.inner.try_borrow_mut() else {
            return;
        };
        if inner.menu.content.paused != paused {
            inner.menu.content.paused = paused;
            inner.slide_switch(Instant::now());
        }
    }

    /// While the menu, or the one it opened over, moves or has something to repaint, the
    /// handle to wait on for its next frame; `None` when it is still.
    pub fn frame_waits(&self) -> Option<transient::FrameWaits> {
        let under = self.under.borrow().as_ref().and_then(|m| m.frame_waits());
        match (self.own_frame_waits(), under) {
            (None, None) => None,
            (Some(h), _) | (None, Some(h)) => Some(h),
        }
    }

    /// [`TrayMenuWindow::frame_waits`] for this menu alone.
    fn own_frame_waits(&self) -> Option<transient::FrameWaits> {
        if self.shared.done.get() || self.shared.hwnd.get().is_none() {
            return None;
        }
        let inner = self.shared.inner.try_borrow().ok()?;
        needs_frame(&inner, Instant::now()).then(transient::request_frame)
    }

    /// Makes the next frame when `signalled` is the frame clock's handle from
    /// [`TrayMenuWindow::frame_waits`], or `None` (the wait timed out). Ends the menu once
    /// its leave is over, and the one it opened over once that one's is.
    pub fn on_frame(&self, signalled: Option<HANDLE>) {
        let under_gone = self.under.borrow().as_ref().map(|m| {
            m.on_frame(signalled);
            !m.is_open()
        });
        if under_gone == Some(true) {
            self.under.replace(None);
        }
        let Some(hwnd) = self.shared.hwnd.get() else {
            return;
        };
        if self.shared.done.get() || !transient::is_frame(signalled) {
            return;
        }
        let ended = {
            let Ok(mut inner) = self.shared.inner.try_borrow_mut() else {
                return;
            };
            let now = Instant::now();
            if !needs_frame(&inner, now) {
                return;
            }
            tick(&mut inner, hwnd, now)
        };
        if ended {
            finish(&self.shared);
        }
    }
}

impl Drop for TrayMenuWindow {
    fn drop(&mut self) {
        finish(&self.shared);
    }
}

fn needs_frame(inner: &Inner, now: Instant) -> bool {
    inner.phase.moving() || inner.stale || inner.moving(now)
}

/// The radius of the opacity slider's thumb's accent centre for `menu`'s state, in DIPs.
fn thumb_centre(menu: &TrayMenu) -> f32 {
    snip_render::thumb_centre_dip(pin_opacity_thumb_state(menu))
}

/// The menu's switch and its opacity slider's thumb, moving as every switch and slider
/// does: the switch swells, stretches and cross-fades ([`SwitchMotion`]); the thumb's
/// accent centre grows and shrinks over [`BUTTON_BLEND`]; each from what shows.
#[derive(Debug, Clone, Copy)]
struct MenuParts {
    knob: SwitchMotion,
    thumb: ScalarBlend,
}

impl MenuParts {
    fn new(on: bool, thumb: f32) -> MenuParts {
        MenuParts {
            knob: SwitchMotion::new(on),
            thumb: ScalarBlend::new(thumb, BUTTON_BLEND),
        }
    }

    /// How they look at `now` for `menu` (its header lit or pressed, its slider hovered or
    /// dragged) with the switch `on`: what changed moves from what shows.
    fn at(&mut self, menu: &TrayMenu, on: bool, now: Instant, animate: bool) -> (SwitchLook, f32) {
        let header = menu.row_state(TrayItem::Shortcuts);
        let hovered = matches!(header, ControlState::Hovered | ControlState::Pressed);
        let pressed = header == ControlState::Pressed;
        self.knob.set(on, hovered, pressed, now, animate);
        self.thumb.set(thumb_centre(menu), now, animate);
        (self.knob.look(now, animate), self.thumb.at(now, animate))
    }

    fn running(&self, now: Instant, animate: bool) -> bool {
        self.knob.running(now, animate) || self.thumb.running(now, animate)
    }
}

/// One frame: fades and moves the window while it enters or leaves, and paints when
/// something changed. True when the menu has ended (its leave is over, or painting failed).
fn tick(inner: &mut Inner, hwnd: HWND, now: Instant) -> bool {
    if inner.phase.moving() {
        let f = menu_frame(inner.phase, now, inner.animate, inner.slide);
        inner.opacity = f.opacity;
        inner.offset = f.offset;
        let placed = Placement::of(&f, inner.origin.y, inner.scale);
        transient::apply_placement(hwnd, inner.origin.x, inner.placed, placed);
        inner.placed = placed;
        if f.done {
            match inner.phase {
                Phase::Entering { .. } => inner.phase = Phase::Shown,
                Phase::Leaving { .. } => return true,
                Phase::Shown => {}
            }
        }
    }
    (inner.stale || inner.moving(now)) && paint(inner, now).is_err()
}

/// Paints the menu as it is at `now` and shows it. A failure marks the window broken, so it
/// is not kept.
fn paint(inner: &mut Inner, now: Instant) -> Result<(), WinError> {
    for &(item, _) in &inner.menu.rows {
        inner.looks.set(item, inner.menu.row_state(item), now);
    }
    let fades: Vec<(TrayItem, ControlState, f32)> = inner.looks.blending(now).collect();
    let (knob, thumb) = inner.parts_at(now);
    // Painted moving, it is painted once more: the last frame of a motion falls short of
    // where it lands.
    inner.stale = inner.moving(now);
    let Inner {
        host,
        menu,
        dark,
        accent,
        surface,
        icons,
        ..
    } = inner;
    let Some(target) = host.as_mut().and_then(Host::target_mut) else {
        return Ok(());
    };
    let icon = icons.as_ref().map(|i| {
        if menu.content.paused {
            &i.paused
        } else {
            &i.normal
        }
    });
    let view = TrayMenuView {
        menu,
        dark: *dark,
        accent: *accent,
        surface: *surface,
        icon,
        switch: knob.on,
        line: knob.fill,
        knob: Some(knob),
        thumb: Some(thumb),
        fades: &fades,
    };
    let painted = target.begin().and_then(|mut p| {
        // Clear: Windows' material shows through wherever the menu paints nothing.
        p.clear([0, 0, 0, 0]);
        paint_tray_menu(&mut p, &view);
        p.finish()
    });
    #[cfg(test)]
    let presented = painted.and_then(|()| {
        if inner.present_immediate {
            target.present_immediate()
        } else {
            target.present()
        }
    });
    #[cfg(not(test))]
    let presented = painted.and_then(|()| target.present());
    if presented.is_err() {
        inner.broken = true;
    }
    presented
}

/// Ends the menu: the window hides and goes back to its slot (destroyed when painting
/// failed); no message reaches this menu any more. Once.
fn finish(shared: &Shared) {
    if shared.done.replace(true) {
        return;
    }
    let Some(hwnd) = shared.hwnd.take() else {
        return;
    };
    // SAFETY: our window, on this thread; fails harmlessly when no poll runs.
    let _ = unsafe { KillTimer(Some(hwnd), UNACTIVATED_POLL) };
    if shared.a11y.is_some() {
        // SAFETY: plain call about our own window.
        unsafe {
            NotifyWinEvent(
                EVENT_SYSTEM_MENUPOPUPEND,
                hwnd,
                OBJID_CLIENT.0,
                CHILDID_SELF as i32,
            );
        }
    }
    let taken = shared
        .inner
        .try_borrow_mut()
        .ok()
        .and_then(|mut inner| inner.host.take().map(|h| (h, inner.broken)));
    // SAFETY: our window, on this thread. The pointer, if set, came from `Rc::into_raw` in
    // `open`; clearing it first means it is taken back exactly once.
    unsafe {
        let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Shared;
        if !raw.is_null() {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Rc::from_raw(raw));
        }
    }
    if let Some((host, broken)) = taken {
        host.put_back(&shared.slot, broken);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg != WM_MOUSEACTIVATE
        && let Some(r) = transient::frame_message(hwnd, msg)
    {
        return r;
    }
    // SAFETY: our window, on its own thread.
    let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const Shared;
    if raw.is_null() {
        if msg == WM_CLOSE {
            // Alt+F4 on the hidden window: it is kept for the next menu.
            return LRESULT(0);
        }
        // SAFETY: the default handling, with the message's own arguments.
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    }
    if msg == WM_NCDESTROY {
        // SAFETY: as above; the last message to this window.
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
        // SAFETY: `raw` came from `Rc::into_raw` in `open`; taken back exactly once.
        let shared = unsafe { Rc::from_raw(raw) };
        shared.hwnd.set(None);
        drop(shared);
        // SAFETY: as above.
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    }
    // SAFETY: the window's reference keeps `raw` alive until WM_NCDESTROY; one more keeps
    // it alive through this call even if the menu ends in it.
    let shared = unsafe {
        Rc::increment_strong_count(raw);
        Rc::from_raw(raw)
    };
    let outcome = handle(&shared, hwnd, msg, wp, lp);
    if let Some(described) = outcome.describe
        && let Some(a) = &shared.a11y
    {
        a.describe(hwnd, &described.0, Some(described.1));
    }
    if outcome.close_now {
        finish(&shared);
    }
    if let Some((item, opacity)) = outcome.picked {
        (shared.on_pick)(item, opacity);
    }
    match outcome.result {
        Some(r) => r,
        // SAFETY: the default handling, with the message's own arguments.
        None => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// What a message led to, acted on once no borrow of the state is held.
#[derive(Default)]
struct Outcome {
    /// The message's result; `None` for the default handling.
    result: Option<LRESULT>,
    /// A row was picked: tell the owner, with the pin menu's opacity.
    picked: Option<(TrayItem, Option<u8>)>,
    /// End the menu now, without its leave (a capture was picked).
    close_now: bool,
    /// Tell Narrator this, with this event.
    describe: Option<(Described, u32)>,
}

/// The key a `WM_KEYDOWN` of `vk` is for the menu.
fn menu_key(vk: u16) -> Option<TrayKey> {
    Some(match vk {
        v if v == VK_UP.0 => TrayKey::Up,
        v if v == VK_DOWN.0 => TrayKey::Down,
        v if v == VK_HOME.0 => TrayKey::Home,
        v if v == VK_END.0 => TrayKey::End,
        v if v == VK_RETURN.0 => TrayKey::Enter,
        v if v == VK_SPACE.0 => TrayKey::Space,
        v if v == VK_ESCAPE.0 => TrayKey::Escape,
        v if v == VK_LEFT.0 => TrayKey::Left,
        v if v == VK_RIGHT.0 => TrayKey::Right,
        v if v == VK_TAB.0 => {
            if key_down(VK_SHIFT.0) {
                TrayKey::Up
            } else {
                TrayKey::Down
            }
        }
        _ => return None,
    })
}

fn handle(shared: &Shared, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Outcome {
    let mut out = Outcome::default();
    let Ok(mut inner) = shared.inner.try_borrow_mut() else {
        return out;
    };
    if msg == WM_DESTROY {
        // Destroyed while in use: release the swap chain while the window still exists.
        inner.broken = true;
        if let Some(host) = inner.host.as_mut() {
            host.release_target();
        }
        out.result = Some(LRESULT(0));
        return out;
    }
    if shared.done.get() {
        return out;
    }
    let handled = Some(LRESULT(0));
    if msg == WM_SETTINGCHANGE {
        inner.set_enabled(animations_enabled());
    }
    if msg == WM_MOUSEACTIVATE {
        out.result = if matches!(inner.phase, Phase::Leaving { .. }) {
            transient::frame_message(hwnd, msg)
        } else {
            Some(LRESULT(MA_ACTIVATE as isize))
        };
        return out;
    }
    // A menu leaves for 167 ms. A second click or key must not pick another command.
    if matches!(inner.phase, Phase::Leaving { .. }) && msg != WM_PAINT {
        if matches!(msg, WM_CLOSE | WM_SYSKEYDOWN | WM_KEYDOWN) {
            out.result = handled;
        }
        return out;
    }
    let response = match msg {
        WM_ACTIVATE => {
            if (wp.0 & 0xffff) as u32 == WA_INACTIVE {
                if inner.active {
                    inner.leave();
                }
            } else {
                inner.active = true;
            }
            // The default handling gives the window the keyboard focus.
            TrayResponse::None
        }
        WM_CLOSE | WM_SYSKEYDOWN => {
            // Alt, F10, Alt+F4: close as Windows' menus do; the window is kept.
            inner.leave();
            out.result = handled;
            TrayResponse::None
        }
        WM_KEYDOWN => {
            out.result = handled;
            match menu_key(wp.0 as u16) {
                Some(TrayKey::Enter | TrayKey::Space) if lp.0 & (1 << 30) != 0 => {
                    TrayResponse::None
                }
                Some(k) => inner.menu.key(k),
                None => TrayResponse::None,
            }
        }
        WM_MOUSEMOVE => {
            out.result = handled;
            if !inner.tracking {
                inner.tracking = true;
                let mut track = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                // SAFETY: a live, complete TRACKMOUSEEVENT for our window.
                let _ = unsafe { TrackMouseEvent(&mut track) };
            }
            if inner.menu.dragging {
                inner.menu.drag(client_point(lp))
            } else if inner.menu.hover(Some(client_point(lp))) {
                TrayResponse::Changed
            } else {
                TrayResponse::None
            }
        }
        WM_MOUSELEAVE => {
            out.result = handled;
            inner.tracking = false;
            if inner.menu.hover(None) {
                TrayResponse::Changed
            } else {
                TrayResponse::None
            }
        }
        WM_LBUTTONDOWN | WM_RBUTTONDOWN => {
            out.result = handled;
            let r = inner.menu.press(client_point(lp));
            if inner.menu.dragging {
                // The slider's thumb follows the pointer past the menu's edges.
                // SAFETY: our window, on this thread.
                unsafe { SetCapture(hwnd) };
            }
            r
        }
        WM_LBUTTONUP | WM_RBUTTONUP => {
            out.result = handled;
            if inner.menu.dragging {
                // SAFETY: releasing the mouse is harmless when this window does not hold it.
                let _ = unsafe { ReleaseCapture() };
            }
            inner.menu.release(client_point(lp))
        }
        WM_PAINT => {
            inner.stale = true;
            TrayResponse::None
        }
        WM_TIMER if wp.0 == UNACTIVATED_POLL => {
            out.result = handled;
            poll_unactivated(&mut inner, hwnd);
            TrayResponse::None
        }
        _ => TrayResponse::None,
    };
    match response {
        TrayResponse::None => {}
        TrayResponse::Changed => inner.stale = true,
        TrayResponse::Close => inner.leave(),
        TrayResponse::Picked(item) => {
            inner.stale = true;
            match item {
                TrayItem::Shortcuts => {
                    inner.slide_switch(Instant::now());
                }
                // A capture: gone at once, so nothing of the menu is over the overlay.
                TrayItem::NewScreenshot | TrayItem::NewRecording | TrayItem::TextExtractor => {
                    out.close_now = true;
                }
                // The slider row: the menu stays open.
                TrayItem::PinOpacity => {}
                TrayItem::OpenFacet
                | TrayItem::Settings
                | TrayItem::Quit
                | TrayItem::ClosePins
                | TrayItem::PinClipboard
                | TrayItem::PinCopy
                | TrayItem::PinSaveAs
                | TrayItem::PinEdit
                | TrayItem::PinZoom100
                | TrayItem::PinClose
                | TrayItem::PinCloseAll
                | TrayItem::PinClickThrough
                | TrayItem::RestorePin
                | TrayItem::EndClickThrough
                | TrayItem::HidePins
                | TrayItem::ShowPins
                | TrayItem::PinHideAll => inner.leave(),
            }
            out.picked = Some((item, inner.menu.pin_opacity()));
        }
    }
    let now = inner.description();
    if now != inner.described {
        let event = match (&now, &inner.described) {
            (Described::Switch(_), Described::Switch(_)) => EVENT_OBJECT_STATECHANGE,
            _ => EVENT_OBJECT_FOCUS,
        };
        inner.described = now.clone();
        out.describe = Some((now, event));
    }
    out
}

/// Where a pin's menu of `size` goes for a right-click at `at`, in the work area `work`, and
/// whether it opens above the pointer: below and to the right of it, as Windows' context
/// menus open, flipped up or left where there is no room; kept inside the work area.
fn place_at_pointer(at: Point, size: snip_geometry::Size, work: Rect) -> (Rect, bool) {
    let (w, h) = (size.w as i32, size.h as i32);
    let left = if at.x + w <= work.right {
        at.x
    } else {
        at.x - w
    };
    let (top, above) = if at.y + h <= work.bottom {
        (at.y, false)
    } else {
        (at.y - h, true)
    };
    let left = left.min(work.right - w).max(work.left);
    let top = top.min(work.bottom - h).max(work.top);
    (
        Rect {
            left,
            top,
            right: left + w,
            bottom: top + h,
        },
        above,
    )
}

/// Whether a menu that never had the activation ends at a poll: the foreground moved to
/// another window since it opened (a click elsewhere activated it), or a mouse button is
/// down with the pointer outside the menu (a click on something that takes no activation,
/// such as a full-screen app in front).
fn leaves_unactivated(foreground_moved: bool, button_down: bool, pointer_inside: bool) -> bool {
    foreground_moved || (button_down && !pointer_inside)
}

/// The poll of a menu that did not get the foreground: [`leaves_unactivated`], asked of
/// Windows. Ends the poll once the menu has the activation (it then closes as it loses
/// it) or starts to leave.
fn poll_unactivated(inner: &mut Inner, hwnd: HWND) {
    let stop = |hwnd| {
        // SAFETY: our window's own timer, on this thread.
        let _ = unsafe { KillTimer(Some(hwnd), UNACTIVATED_POLL) };
    };
    let Some(foreground) = inner.unactivated_foreground else {
        stop(hwnd);
        return;
    };
    if inner.active || matches!(inner.phase, Phase::Leaving { .. }) {
        inner.unactivated_foreground = None;
        stop(hwnd);
        return;
    }
    // SAFETY: plain queries; the structs are live locals.
    let (now, button_down, inside) = unsafe {
        let down = |vk: VIRTUAL_KEY| GetAsyncKeyState(i32::from(vk.0)) < 0;
        let mut at = POINT::default();
        let mut rect = RECT::default();
        let inside = GetCursorPos(&mut at).is_ok()
            && GetWindowRect(hwnd, &mut rect).is_ok()
            && (rect.left..rect.right).contains(&at.x)
            && (rect.top..rect.bottom).contains(&at.y);
        (
            GetForegroundWindow().0 as isize,
            down(VK_LBUTTON) || down(VK_RBUTTON) || down(VK_MBUTTON),
            inside,
        )
    };
    if leaves_unactivated(now != foreground, button_down, inside) {
        info!("tray menu: a click elsewhere closes it (it never had the foreground)");
        inner.unactivated_foreground = None;
        stop(hwnd);
        inner.leave();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The annotation service is made once per thread: the one [`TrayMenuWindow::prepare`]
    /// makes is the one every menu opened later on that thread uses.
    #[test]
    fn the_annotation_service_is_made_once_per_thread() {
        std::thread::spawn(|| {
            let first = annotations().expect("the service");
            let later = annotations().expect("the service");
            assert!(Rc::ptr_eq(&first, &later));
        })
        .join()
        .unwrap();
    }

    /// A menu Windows refused the foreground still closes on a
    /// click elsewhere; a press on the menu itself, or nothing, keeps it.
    #[test]
    fn a_menu_without_the_activation_closes_on_a_click_elsewhere() {
        assert!(
            leaves_unactivated(true, false, false),
            "another window came forward"
        );
        assert!(leaves_unactivated(false, true, false), "a press outside");
        assert!(
            !leaves_unactivated(false, true, true),
            "a press on the menu"
        );
        assert!(!leaves_unactivated(false, false, false), "nothing happened");
        assert!(!leaves_unactivated(false, false, true));
    }

    #[test]
    fn a_pin_menu_opens_below_right_of_the_pointer_and_flips_at_the_edges() {
        let size = snip_geometry::Size { w: 240, h: 300 };
        let work = Rect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        let (r, above) = place_at_pointer(Point { x: 100, y: 100 }, size, work);
        assert_eq!((r.left, r.top, above), (100, 100, false));
        let (r, above) = place_at_pointer(Point { x: 1800, y: 900 }, size, work);
        assert_eq!((r.right, r.bottom, above), (1800, 900, true));
    }

    #[test]
    fn the_menu_shows_the_pause_state_and_snips_keys() {
        let mut settings = Settings::default();
        let c = menu_content(&settings, false);
        assert!(!c.paused);
        assert_eq!(c.screenshot_keys, ["Win", "Shift", "S"]);
        assert_eq!(c.text_keys, ["Win", "Shift", "T"]);
        assert_eq!(c.text_extractor, settings.text.enabled);
        // New recording, under the same condition as Home's New options.
        settings.recording.enabled = true;
        assert!(menu_content(&settings, false).recording);
        settings.recording.enabled = false;
        assert!(!menu_content(&settings, false).recording);
        assert!(menu_content(&settings, true).paused);
        // The screenshot key left to Windows: PrtScn opens the overlay, so it shows.
        settings.shortcuts.take_screenshot_key = false;
        assert_eq!(menu_content(&settings, false).screenshot_keys, ["PrtScn"]);
        // ...unless PrtScn takes the whole screen at once, or is Windows' too.
        settings.shortcuts.print_screen_full_screen = true;
        assert!(menu_content(&settings, false).screenshot_keys.is_empty());
        settings.shortcuts.take_text_key = false;
        assert!(menu_content(&settings, false).text_keys.is_empty());
    }

    #[test]
    fn motion_pass_menu_lands_before_the_fade_finishes_in_both_directions() {
        let start = Instant::now();
        for slide in [FLYOUT_SLIDE_DIP, -FLYOUT_SLIDE_DIP] {
            let enter = Phase::Entering {
                start,
                from_opacity: 0.0,
                from_offset: slide,
            };
            let landed = menu_frame(enter, start + MOVING_FADE, true, slide);
            assert_eq!(landed.offset, 0.0);
            assert!(landed.done);
        }
    }

    #[test]
    fn it_opens_and_closes_as_the_command_menus_do() {
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let enter = Phase::Entering {
            start: t0,
            from_opacity: 0.0,
            from_offset: 8.0,
        };
        let f = menu_frame(enter, t0, true, 8.0);
        assert_eq!((f.opacity, f.offset, f.done), (0.0, 8.0, false));
        // The whole-pixel slide lands early in the 83 ms fade.
        let early = menu_frame(enter, ms(60), true, 8.0);
        assert!(
            (early.opacity - 60.0 / 83.0).abs() < 1e-3 && early.offset < 2.0,
            "{early:?}"
        );
        let rest = menu_frame(enter, ms(167), true, 8.0);
        assert_eq!((rest.opacity, rest.offset, rest.done), (1.0, 0.0, true));
        let leave = Phase::Leaving {
            start: t0,
            from_opacity: 1.0,
            from_offset: 0.0,
        };
        // The opacity evenly over 83 ms, the slide on accelerate (slow at first), frame by
        // frame at 60 and 240 Hz as the windows' command menus; faded out, it is gone.
        for hz in [60_u32, 240] {
            for n in 0..=hz / 6 {
                let t = n as f32 / hz as f32;
                let at = t0 + Duration::from_secs_f32(t);
                let (i, o) = (
                    menu_frame(enter, at, true, 8.0),
                    menu_frame(leave, at, true, 8.0),
                );
                let faded = (t / 0.083).min(1.0);
                assert!((i.opacity - faded).abs() < 1e-3, "{hz} Hz in {n}: {i:?}");
                assert!(
                    (o.opacity - (1.0 - faded)).abs() < 1e-3,
                    "{hz} Hz out {n}: {o:?}"
                );
                assert!(
                    (o.offset - 8.0 * accelerate(t / 0.167)).abs() < 1e-2,
                    "{o:?}"
                );
                assert_eq!(o.done, t >= 0.083, "{hz} Hz out {n}: {o:?}");
            }
        }
        let gone = menu_frame(leave, ms(167), true, 8.0);
        assert_eq!((gone.opacity, gone.offset, gone.done), (0.0, 8.0, true));
        // Animation effects off: at once.
        assert!(menu_frame(enter, t0, false, 8.0).done);
        assert!(menu_frame(leave, t0, false, 8.0).done);
    }

    /// The pin menu's opacity slider answers as every slider: pressed while hovered at
    /// 20 ms and let go at 40, its thumb's accent centre (6, 7 and 5 DIPs at rest) moves on
    /// from what shows at each change, frame by frame at 60 and 240 Hz (it jumped to each
    /// size); with "Animation effects" off, at once.
    #[test]
    fn the_pin_menu_s_slider_thumb_answers_as_every_slider() {
        let content = TrayMenuContent {
            pin_opacity: Some(80),
            ..Default::default()
        };
        for hz in [60u64, 240] {
            let frame = Duration::from_nanos(1_000_000_000 / hz);
            let mut menu = tray_menu(content.clone(), 100);
            let mut parts = MenuParts::new(true, thumb_centre(&menu));
            let t0 = Instant::now();
            let mut last = parts.at(&menu, true, t0, true).1;
            assert_eq!(last, 6.0);
            let mut n = 0u32;
            for (at_ms, change) in [(0u64, 0), (20, 1), (40, 2)] {
                let at = t0 + Duration::from_millis(at_ms);
                while t0 + frame * n < at {
                    last = parts.at(&menu, true, t0 + frame * n, true).1;
                    n += 1;
                }
                let before = parts.at(&menu, true, at, true).1;
                match change {
                    0 => menu.highlight = Some(TrayItem::PinOpacity),
                    1 => menu.dragging = true,
                    _ => menu.dragging = false,
                }
                let after = parts.at(&menu, true, at, true).1;
                assert!(
                    (after - before).abs() < 1e-4,
                    "{hz} Hz at {at_ms} ms: {before} then {after}"
                );
                assert!(
                    (before - last).abs() <= 1.0,
                    "{hz} Hz: {last} then {before}"
                );
            }
            let settled = t0 + Duration::from_millis(40) + BUTTON_BLEND;
            assert_eq!(parts.at(&menu, true, settled, true).1, 7.0);
            assert!(!parts.running(settled, true));
            let mut off = MenuParts::new(true, 6.0);
            menu.dragging = true;
            assert_eq!(off.at(&menu, true, t0, false).1, 5.0);
            assert!(!off.running(t0, false));
        }
    }

    #[test]
    fn tray_switch_rests_on_open_and_its_line_follows_its_fill() {
        let menu = tray_menu(TrayMenuContent::default(), 100);
        let mut inner = menu_state(menu, None);
        inner.animate = true;
        assert!(!inner.moving(Instant::now()));
        let start = Instant::now();
        inner.menu.content.paused = true;
        inner.slide_switch(start);
        let mid = start + BUTTON_BLEND / 2;
        let look = inner.parts_at(mid).0;
        assert_eq!(look.fill, 0.5);
        assert!(inner.moving(mid));
        inner.set_enabled(false);
        assert_eq!(inner.parts_at(mid).0.fill, 0.0);
        inner.set_enabled(true);
        assert!(!inner.moving(mid));
    }

    fn menu_state(menu: TrayMenu, host: Option<Host>) -> Inner {
        Inner {
            host,
            broken: false,
            menu,
            dark: false,
            accent: [0; 4],
            surface: Surface::System,
            icons: None,
            origin: Point { x: 0, y: 0 },
            scale: 100,
            slide: 0.0,
            opacity: 1.0,
            offset: 0.0,
            placed: Placement { alpha: 255, y: 0 },
            phase: Phase::Shown,
            animate: false,
            stale: false,
            looks: Looks::new(false, row_pace),
            parts: MenuParts::new(true, 6.0),
            active: false,
            unactivated_foreground: None,
            tracking: false,
            described: Described::Menu,
            present_immediate: false,
        }
    }

    /// A pin's menu, shown at rest, in a window that is made hidden and never shown, with
    /// Animation effects off (each motion ends at its next frame).
    fn hidden_menu(renderer: &Renderer, slot: &HostSlot) -> TrayMenuWindow {
        let content = TrayMenuContent {
            pin_opacity: Some(100),
            ..Default::default()
        };
        let menu = tray_menu(content, 100);
        let rect = Rect {
            left: 0,
            top: 0,
            right: menu.size.w as i32,
            bottom: menu.size.h as i32,
        };
        let host = Host::take_or_new(slot, renderer, |r| new_host(r, rect)).unwrap();
        let hwnd = host.hwnd();
        let inner = menu_state(menu, Some(host));
        TrayMenuWindow {
            shared: Rc::new(Shared {
                inner: RefCell::new(inner),
                on_pick: Box::new(|_, _| {}),
                slot: Rc::clone(slot),
                hwnd: Cell::new(Some(hwnd)),
                done: Cell::new(false),
                a11y: None,
            }),
            under: RefCell::new(None),
        }
    }

    #[test]
    fn a_held_menu_key_moves_on_but_switches_shortcuts_only_once() {
        let renderer = Renderer::new(snip_render::Backend::Software).unwrap();
        let window = hidden_menu(&renderer, &HostSlot::default());
        let shared = &window.shared;
        shared.inner.borrow_mut().menu = tray_menu(TrayMenuContent::default(), 100);
        let key = |vk: VIRTUAL_KEY, repeat: bool| {
            let lp = LPARAM(1 | if repeat { 1 << 30 } else { 0 });
            handle(
                shared,
                shared.hwnd.get().unwrap(),
                WM_KEYDOWN,
                WPARAM(vk.0.into()),
                lp,
            )
            .picked
        };
        key(VK_HOME, false);
        for vk in [VK_SPACE, VK_RETURN] {
            assert_eq!(key(vk, false), Some((TrayItem::Shortcuts, None)));
            assert_eq!(key(vk, true), None);
        }
        assert!(!shared.inner.borrow().menu.content.paused);
        key(VK_DOWN, false);
        let first = shared.inner.borrow().menu.highlight;
        key(VK_DOWN, true);
        assert_ne!(shared.inner.borrow().menu.highlight, first);
    }

    #[test]
    fn a_dismissed_menu_takes_no_click_or_key_during_its_leave() {
        let renderer = Renderer::new(snip_render::Backend::Software).unwrap();
        let window = hidden_menu(&renderer, &HostSlot::default());
        let shared = &window.shared;
        let hwnd = shared.hwnd.get().unwrap();
        let key =
            |vk: VIRTUAL_KEY| handle(shared, hwnd, WM_KEYDOWN, WPARAM(vk.0.into()), LPARAM(1));
        let row = shared.inner.borrow().menu.row(TrayItem::PinClose).unwrap();
        let at = LPARAM(((row.top + 1) as isize) << 16 | (row.left + 1) as isize);
        handle(shared, hwnd, WM_LBUTTONDOWN, WPARAM(0), at);
        key(VK_ESCAPE);
        let click = handle(shared, hwnd, WM_LBUTTONUP, WPARAM(0), at);
        let enter = key(VK_RETURN);
        assert_eq!((click.picked, enter.picked), (None, None));
    }

    /// Told to leave (a pin closing or hidden under it), the menu plays its leave and ends
    /// at its last frame, its window back in the slot, rather than going at once.
    #[test]
    fn a_menu_told_to_leave_ends_with_its_leave() {
        let renderer = Renderer::new(snip_render::Backend::Software).unwrap();
        let slot = HostSlot::default();
        let menu = hidden_menu(&renderer, &slot);
        assert!(menu.frame_waits().is_none(), "at rest");
        menu.leave();
        assert!(menu.is_open() && menu.frame_waits().is_some());
        menu.on_frame(None);
        assert!(!menu.is_open());
        assert!(slot.borrow().is_some());
    }

    /// Opened over a menu still showing (a right-click again), the new menu lets the old
    /// one play its leave under it: the old ends at its last frame, the new stays.
    #[test]
    fn a_menu_opened_over_another_lets_it_leave() {
        let renderer = Renderer::new(snip_render::Backend::Software).unwrap();
        let slot = HostSlot::default();
        let old = hidden_menu(&renderer, &slot);
        let new = hidden_menu(&renderer, &slot);
        new.over(old);
        assert!(new.under.borrow().as_ref().is_some_and(|m| m.is_open()));
        assert!(new.frame_waits().is_some(), "the old one leaves");
        new.on_frame(None);
        assert!(new.under.borrow().is_none(), "gone at its last frame");
        assert!(new.is_open() && new.frame_waits().is_none());
        assert!(slot.borrow().is_some());
    }

    /// The switch, and a row the pointer left with the opacity slider's thumb it went to,
    /// end at a frame that shows them settled, not a step short of it until the menu's next
    /// change. Each on its own: the switch moves longest and would paint the others' ends.
    #[test]
    fn the_tray_menu_s_switch_rows_and_thumb_come_to_rest() {
        let renderer = Renderer::new(snip_render::Backend::Software).unwrap();
        let slot = HostSlot::default();
        // The knob, its line, the slider's thumb, how many rows still blend.
        for (part, turned, settled) in [
            ("the tray menu's switch", true, (0.0, 0.0, 6.0, 0)),
            ("the tray menu's rows and thumb", false, (1.0, 1.0, 7.0, 0)),
        ] {
            snip_render::assert_last_frame_is_settled(
                part,
                Duration::from_millis(600),
                &settled,
                || {
                    let menu = hidden_menu(&renderer, &slot);
                    let now = Instant::now();
                    {
                        let mut inner = menu.shared.inner.borrow_mut();
                        let inner = &mut *inner;
                        inner.present_immediate = true;
                        inner.animate = true;
                        inner.looks = Looks::new(true, row_pace);
                        if turned {
                            inner.menu.content.paused = true;
                            inner.slide_switch(now);
                        } else {
                            let left = inner.menu.rows[0].0;
                            assert_ne!(left, TrayItem::PinOpacity);
                            inner.menu.highlight = Some(left);
                            paint(inner, now).unwrap();
                            inner.menu.highlight = Some(TrayItem::PinOpacity);
                            inner.stale = true;
                        }
                    }
                    ((menu, (-1.0, -1.0, 0.0, usize::MAX)), now)
                },
                |(menu, drawn), now| {
                    let hwnd = menu.shared.hwnd.get().unwrap();
                    let mut inner = menu.shared.inner.borrow_mut();
                    if !needs_frame(&inner, now) {
                        return None;
                    }
                    assert!(!tick(&mut inner, hwnd, now));
                    let (knob, thumb) = inner.parts_at(now);
                    *drawn = (knob.on, knob.fill, thumb, inner.looks.blending(now).count());
                    Some(*drawn)
                },
            );
        }
    }
}
