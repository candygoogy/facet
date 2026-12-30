//! Narrator on the overlay ("Keyboard and Narrator"): a UI Automation
//! fragment provider for the controls Facet draws itself, which Windows cannot see (Direct2D, no child windows).
//!
//! Each overlay window answers `WM_GETOBJECT` (with `UiaRootObjectId`) with a fragment
//! root ([`Root`]) whose children are the capture bar (a tool bar holding its controls, the
//! open drop-down's menu items under its button), the Quick markup toolbar (or the Record
//! side's Start bar), and in Window mode the highlighted window ("{0} button"). Every
//! element ([`Node`]) has Snipping Tool's name, a role (button, toggle button, combo
//! box, menu button, menu item), its state (toggled, expanded, enabled), its bounds from the
//! bars' layout, its shortcut and its access key. Invoke, Toggle, Expand and Collapse post
//! [`WM_UIA_ACT`] to the window, which does what a key on the focused control does.
//!
//! The overlay keeps the model ([`Tree`]) current, and raises events (focus changes, toggle
//! and expand changes, the notifications "Selection area changed dimensions…", "Keyboard
//! Snipping Activated" and the capture mode's), only once a client asked for a root
//! ([`Uia::served`]) and while [`UiaClientsAreListening`] says one listens, asked at each
//! session's start and then at most once a second ([`ListenGate`]). When none listens any
//! more the roots and the model are dropped; the next `WM_GETOBJECT` makes them again.
//! Without a screen reader nothing here runs.
//!
//! Provider calls may come on any thread: the providers hold only an `Arc` to the model
//! behind a mutex and the window's handle, never the overlay's state. The mutex is never
//! held while an event is raised (a raise may call the providers back on this thread).

// Windows' own constant names (`UIA_NamePropertyId`...) are matched on as they are written.
#![allow(non_upper_case_globals)]

use std::borrow::Cow;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::mem::ManuallyDrop;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use snip_geometry::{Point, Rect, WindowInfo};
use snip_render::{Bar, Control, ControlId, ControlState, access_keys};
use tracing::debug;
use windows::Win32::Foundation::{
    E_FAIL, E_OUTOFMEMORY, HWND, LPARAM, LRESULT, VARIANT_FALSE, VARIANT_TRUE, WPARAM,
};
use windows::Win32::System::Com::SAFEARRAY;
use windows::Win32::System::Ole::{SafeArrayCreateVector, SafeArrayDestroy, SafeArrayPutElement};
use windows::Win32::System::Variant::{VARIANT, VT_BOOL, VT_BSTR, VT_I4};
use windows::Win32::UI::Accessibility::{
    ExpandCollapseState, ExpandCollapseState_Collapsed, ExpandCollapseState_Expanded,
    IExpandCollapseProvider, IExpandCollapseProvider_Impl, IInvokeProvider, IInvokeProvider_Impl,
    IRangeValueProvider, IRangeValueProvider_Impl, IRawElementProviderFragment,
    IRawElementProviderFragment_Impl, IRawElementProviderFragmentRoot,
    IRawElementProviderFragmentRoot_Impl, IRawElementProviderSimple,
    IRawElementProviderSimple_Impl, IToggleProvider, IToggleProvider_Impl, IWindowProvider,
    IWindowProvider_Impl, NavigateDirection, NavigateDirection_FirstChild,
    NavigateDirection_LastChild, NavigateDirection_NextSibling, NavigateDirection_Parent,
    NavigateDirection_PreviousSibling, NotificationKind, NotificationKind_ActionCompleted,
    NotificationKind_Other, NotificationProcessing, NotificationProcessing_ImportantMostRecent,
    NotificationProcessing_MostRecent, ProviderOptions, ProviderOptions_ServerSideProvider,
    ToggleState, ToggleState_Off, ToggleState_On, UIA_AcceleratorKeyPropertyId,
    UIA_AccessKeyPropertyId, UIA_AutomationFocusChangedEventId, UIA_AutomationIdPropertyId,
    UIA_ButtonControlTypeId, UIA_CONTROLTYPE_ID, UIA_ComboBoxControlTypeId,
    UIA_ControlTypePropertyId, UIA_CustomControlTypeId, UIA_E_ELEMENTNOTAVAILABLE,
    UIA_E_ELEMENTNOTENABLED, UIA_ExpandCollapseExpandCollapseStatePropertyId,
    UIA_ExpandCollapsePatternId, UIA_HasKeyboardFocusPropertyId, UIA_HelpTextPropertyId,
    UIA_InvokePatternId, UIA_IsEnabledPropertyId, UIA_IsKeyboardFocusablePropertyId,
    UIA_MenuItemControlTypeId, UIA_NamePropertyId, UIA_PATTERN_ID, UIA_PROPERTY_ID,
    UIA_RangeValuePatternId, UIA_SliderControlTypeId, UIA_TogglePatternId,
    UIA_ToggleToggleStatePropertyId, UIA_ToolBarControlTypeId, UIA_WindowControlTypeId,
    UIA_WindowPatternId, UiaAppendRuntimeId, UiaClientsAreListening, UiaDisconnectProvider,
    UiaHostProviderFromHwnd, UiaRaiseAutomationEvent, UiaRaiseAutomationPropertyChangedEvent,
    UiaRaiseNotificationEvent, UiaRect, UiaReturnRawElementProvider, UiaRootObjectId,
    WindowInteractionState, WindowInteractionState_Running, WindowVisualState,
    WindowVisualState_Normal,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP, WM_CLOSE};
use windows::core::{BOOL, BSTR, Error, HRESULT, IUnknown, implement};
use windows_core::IUnknownImpl;

/// Posted to an overlay window by a provider: `wParam` the [`Act`], `lParam` the element's
/// [`Element::uid`]. The overlay acts as a key on that control would.
pub(crate) const WM_UIA_ACT: u32 = WM_APP + 0x45;

/// The overlay window's help text, as Snipping Tool's selection pane has it
/// (`SelectionPaneHelpText`).
pub(crate) const SELECTION_PANE_HELP: &str = "Press \"Enter\" key to start selecting an area";
/// Said when Enter starts keyboard selection (`KeyboardSnippingActivated`).
pub(crate) const KEYBOARD_SNIPPING_ACTIVATED: &str = "Keyboard Snipping Activated";
/// Said when the photo and video switch changes (`CaptureModeSwitchOffContent`,
/// `CaptureModeSwitchOnContent`).
pub(crate) const CAPTURE_MODE_SNIPPING: &str = "Capture mode set to snipping";
pub(crate) const CAPTURE_MODE_RECORDING: &str = "Capture mode set to screen recording";
/// The capture bar's name (`ScreenshotOverlayToolbar/AutomationProperties/Name`, "Snipping
/// Tool" become "Facet").
pub(crate) const OVERLAY_TOOLBAR: &str = "Facet overlay toolbar";
/// The colour picker's bar (`ColorPickerToolbar/AutomationProperties/Name`).
pub(crate) const COLOR_PICKER_TOOLBAR: &str = "Colour picker toolbar";
/// The Record side's Start bar (`RecordingOverlayToolbar/AutomationProperties/Name`).
pub(crate) const RECORDING_TOOLBAR: &str = "Screen recording toolbar";
/// The Quick markup toolbar. TODO: observe Snipping Tool's name for it.
pub(crate) const MARKUP_TOOLBAR: &str = "Quick mark-up toolbar";

/// At most one size announcement this often while the selection changes; the last size
/// waits for the release (or the key's) ([`SizeAnnouncer`]).
pub(crate) const ANNOUNCE_EVERY: Duration = Duration::from_millis(500);

/// What an element is, for Narrator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Role {
    /// A bar holding controls.
    ToolBar,
    /// A button that acts once.
    Button,
    /// A button that stays on or off: a tool, a switch.
    Toggle,
    /// The mode drop-down: a combo box that opens a menu.
    ComboBox,
    /// Adjustable value and upper bound in whole units, starting at zero.
    Slider(u8, u8, u8),
    /// A button that opens a menu or a flyout (More tools, Quick redact options).
    MenuButton,
    /// An item of the open drop-down's menu.
    MenuItem,
    /// Window mode's highlighted window: its name says "button" itself ("{0} button").
    Placeholder,
}

impl Role {
    fn control_type(self) -> UIA_CONTROLTYPE_ID {
        match self {
            Role::Slider(..) => UIA_SliderControlTypeId,
            Role::ToolBar => UIA_ToolBarControlTypeId,
            Role::Button | Role::Toggle | Role::MenuButton => UIA_ButtonControlTypeId,
            Role::ComboBox => UIA_ComboBoxControlTypeId,
            Role::MenuItem => UIA_MenuItemControlTypeId,
            Role::Placeholder => UIA_CustomControlTypeId,
        }
    }

    fn focusable(self) -> bool {
        !matches!(self, Role::ToolBar | Role::Placeholder)
    }
}

/// Which list a control comes from: the same id may sit in two.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Group {
    /// The capture bar (or the colour picker's bar in its place).
    Bar,
    /// The open drop-down's menu.
    Menu,
    /// The Quick markup toolbar, or the Record side's Start bar.
    Toolbar,
}

/// What an element stands for; its runtime id is made from it, so it stays the same while
/// the element does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Key {
    /// A bar itself.
    Bar(Group),
    /// A control of a bar or menu.
    Control(Group, ControlId),
    /// Window mode's highlighted window, by its handle.
    Window(u64),
}

impl Key {
    /// The element's part of its runtime id: a hash of the key, positive and never 0.
    pub(crate) fn uid(self) -> i32 {
        let mut h = DefaultHasher::new();
        self.hash(&mut h);
        let v = (h.finish() & 0x7fff_ffff) as i32;
        v.max(1)
    }
}

/// One element of the tree.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Element {
    pub key: Key,
    /// [`Key::uid`].
    pub uid: i32,
    /// The element it sits in; `None` for the window's own children.
    pub parent: Option<usize>,
    pub name: Cow<'static, str>,
    pub help: Option<&'static str>,
    /// Its shortcut, from the tooltip's brackets ("Ctrl + C") or the bar's
    /// [`Bar::tool_shortcut`].
    pub accelerator: Option<Cow<'static, str>>,
    /// Its access key, as Windows writes a key tip sequence ("Alt, E, R").
    pub access_key: Option<&'static str>,
    pub role: Role,
    /// For a toggle or a menu item: on or not.
    pub checked: Option<bool>,
    /// For a combo box or a menu button: its menu open or not.
    pub expanded: Option<bool>,
    pub enabled: bool,
    /// In physical pixels on the virtual desktop (screen coordinates).
    pub rect: Rect,
}

/// The elements of the open overlay, and the one with the keyboard focus.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Tree {
    /// Parents before their children; siblings in Tab order.
    pub elements: Vec<Element>,
    pub focus: Option<usize>,
    /// Keyboard focus inside the toolbar flyout, announced while its owner keeps focus.
    flyout_item: Option<Cow<'static, str>>,
    editor_window: bool,
}

fn centre(r: Rect) -> Point {
    Point {
        x: r.left + (r.right - r.left) / 2,
        y: r.top + (r.bottom - r.top) / 2,
    }
}

impl Tree {
    pub(crate) fn flyout(&mut self, f: &snip_render::Flyout, focus: Option<ControlId>) {
        use snip_draw::BlurToolLook;
        let owner = crate::markup::flyout_owner(f.kind);
        if matches!(
            owner,
            ControlId::RedactOptions | ControlId::Frame | ControlId::Spotlight
        ) && let Some(i) = self.find(Key::Control(Group::Toolbar, owner))
        {
            self.elements[i].expanded = Some(true);
        }
        let Some(c) = f.controls.iter().find(|c| Some(c.id) == focus) else {
            return;
        };
        let (name, _) = spoken(c, false);
        self.flyout_item = Some(if let Some(on) = f.switch(c.id) {
            format!("{name}, {}", if on { "on" } else { "off" }).into()
        } else if let Some(slider) = f.slider_for(c.id) {
            let value = slider.value.round() as i32;
            match c.id {
                ControlId::Thickness if value == 1 => format!("{name}, 1 pixel"),
                ControlId::Thickness => format!("{name}, {value} pixels"),
                ControlId::BlurStrength if f.style.blur.look == BlurToolLook::Pixelate => {
                    format!("Pixel size, {value}")
                }
                _ => format!("{name}, {value}"),
            }
            .into()
        } else if c.state == ControlState::Checked {
            format!("{name}, selected").into()
        } else {
            name
        });
    }

    /// The editor is a single ordinary window. Frame controls are children
    /// of the Frame button, with physical coordinates as drawn.
    pub(crate) fn editor(
        &mut self,
        bar: &Bar,
        flyout: Option<&snip_render::Flyout>,
        focus: Option<ControlId>,
        origin: Point,
    ) {
        use snip_render::{FlyoutKind, FrameItem};
        self.editor_window = true;
        if let Some(toolbar) = self.elements.first_mut() {
            toolbar.name = "Editor toolbar".into();
        }
        if let Some(f) = flyout {
            self.flyout(f, focus);
            if matches!(f.kind, FlyoutKind::Frame(_) | FlyoutKind::Spotlight(_))
                && let Some(parent) = self.find(Key::Control(
                    Group::Toolbar,
                    crate::markup::flyout_owner(f.kind),
                ))
            {
                for c in &f.controls {
                    let mut e = element(c, Group::Toolbar, parent, false, bar);
                    if let Some(s) = f.slider_for(c.id) {
                        e.role = Role::Slider(s.value as u8, s.max as u8, s.min as u8);
                    } else if let Some(on) = f.switch(c.id) {
                        e.role = Role::Toggle;
                        e.checked = Some(on);
                    } else if matches!(
                        c.id,
                        ControlId::FrameItem(
                            FrameItem::Look(_) | FrameItem::Ratio(_) | FrameItem::Swatch(_)
                        )
                    ) {
                        e.role = Role::Toggle;
                        e.checked = Some(c.state == ControlState::Checked);
                    }
                    if c.id == ControlId::FrameItem(FrameItem::Look(3)) {
                        e.help = Some("Copies and saved pictures include your wallpaper");
                    }
                    if focus == Some(c.id) {
                        self.focus = Some(self.elements.len());
                    }
                    self.elements.push(e);
                }
            }
        }
        for item in &mut self.elements {
            item.rect = item.rect.translate(origin.x, origin.y);
        }
    }

    fn is_editor(&self) -> bool {
        self.editor_window
    }

    pub(crate) fn find(&self, key: Key) -> Option<usize> {
        self.elements.iter().position(|e| e.key == key)
    }

    pub(crate) fn by_uid(&self, uid: i32) -> Option<usize> {
        self.elements.iter().position(|e| e.uid == uid)
    }

    /// The children of `of`; for `None`, the elements directly in the window at `bounds`
    /// (those whose centre is on it).
    pub(crate) fn children(&self, of: Option<usize>, bounds: Rect) -> Vec<usize> {
        self.elements
            .iter()
            .enumerate()
            .filter(|(_, e)| e.parent == of && (of.is_some() || bounds.contains(centre(e.rect))))
            .map(|(i, _)| i)
            .collect()
    }

    /// The innermost element at `p` in the window at `bounds`, a control before its bar.
    pub(crate) fn hit(&self, p: Point, bounds: Rect) -> Option<usize> {
        if !bounds.contains(p) {
            return None;
        }
        let len = self.elements.len();
        (0..len)
            .rev()
            .find(|&i| self.elements[i].rect.contains(p) && self.elements[i].role != Role::ToolBar)
            .or_else(|| (0..len).rev().find(|&i| self.elements[i].rect.contains(p)))
    }

    /// The window (of `windows`) an element shows on: the one its top-level ancestor's
    /// centre is on.
    pub(crate) fn window_of(&self, i: usize, windows: &[(isize, Rect)]) -> Option<isize> {
        let mut top = i;
        while let Some(p) = self.elements.get(top).and_then(|e| e.parent) {
            top = p;
        }
        let c = centre(self.elements.get(top)?.rect);
        windows.iter().find(|(_, b)| b.contains(c)).map(|(h, _)| *h)
    }
}

/// What the tree is made from: the overlay's bars and focus as they show.
pub(crate) struct Inputs<'a> {
    /// The capture bar (or the colour picker's); `None` while it is away.
    pub bar: Option<&'a Bar>,
    /// The Record side of the switch is selected.
    pub video: bool,
    /// The Quick markup toolbar or the Start bar, as shown.
    pub toolbar: Option<&'a Bar>,
    /// The control with the keyboard focus (Tab, arrows, access keys).
    pub focus: Option<ControlId>,
    /// Window mode: the window under the pointer.
    pub window: Option<&'a WindowInfo>,
}

/// The name Narrator reads for control `c`, and its shortcut: Snipping Tool's
/// `AutomationProperties/Name` where it differs from the tooltip, else the tooltip without
/// its bracketed shortcut ("Copy (Ctrl + C)" is "Copy", shortcut "Ctrl + C").
pub(crate) fn spoken(c: &Control, video: bool) -> (Cow<'static, str>, Option<&'static str>) {
    if let Some(name) = c.id.narrator_name() {
        return (Cow::Borrowed(name), None);
    }
    match c.id {
        // `RecordingModeDropdown/AutomationProperties/Name`, and
        // `snippingModeDropdown/AutomationProperties/Name` with screenshot for snipping.
        ControlId::ModeMenu if video => return ("Recording Area Drop-down Menu".into(), None),
        ControlId::ModeMenu => return ("Screenshot Area Drop-down Menu".into(), None),
        // `CloseScreenshotOverlayToolbarAutomationName`.
        ControlId::Close if !video => return ("Close".into(), Some("Esc")),
        // The Copy tooltip lists both actions. Each has its own accelerator.
        ControlId::Copy => return ("Copy".into(), Some("Ctrl + C")),
        ControlId::MenuCopyPngFile => return (c.tooltip.into(), Some("Ctrl + Shift + C")),
        _ => {}
    }
    let tip = c.tooltip;
    match tip.strip_suffix(')').and_then(|t| t.rsplit_once(" (")) {
        Some((name, keys)) => (Cow::Borrowed(name), Some(keys)),
        None => (Cow::Borrowed(tip), None),
    }
}

/// The role of control `id` in `group`, and whether it is on.
fn role_of(c: &Control, group: Group, dropdown: bool) -> (Role, Option<bool>) {
    let on = c.state == ControlState::Checked;
    if group == Group::Menu {
        return (Role::MenuItem, Some(on));
    }
    match c.id {
        ControlId::ModeMenu => (Role::ComboBox, None),
        ControlId::MoreTools | ControlId::Spotlight | ControlId::RedactOptions => {
            (Role::MenuButton, None)
        }
        _ if dropdown => (Role::MenuButton, None),
        ControlId::QuickMarkup
        | ControlId::Frame
        | ControlId::Photo
        | ControlId::Video
        | ControlId::Select
        | ControlId::Pen
        | ControlId::Highlighter
        | ControlId::Eraser
        | ControlId::Shapes
        | ControlId::AddText
        | ControlId::Blur
        | ControlId::ScanText
        | ControlId::CopyOnClick
        | ControlId::ExtractorAutoCopy
        | ControlId::ExtractorRemoveLineBreaks
        | ControlId::RecSystemSound
        | ControlId::RecMicrophone => (Role::Toggle, Some(on)),
        _ if on => (Role::Toggle, Some(true)),
        _ => (Role::Button, None),
    }
}

/// An access key as Windows writes a key tip sequence: "Alt, Q", "Alt, E, R".
fn access_key_text(keys: &str) -> Option<&'static str> {
    match keys {
        "A" => Some("Alt, A"),
        "B" => Some("Alt, B"),
        "C" => Some("Alt, C"),
        "ER" => Some("Alt, E, R"),
        "H" => Some("Alt, H"),
        "I" => Some("Alt, I"),
        "M" => Some("Alt, M"),
        "P" => Some("Alt, P"),
        "Q" => Some("Alt, Q"),
        "R" => Some("Alt, R"),
        "S" => Some("Alt, S"),
        "TA" => Some("Alt, T, A"),
        "TC" => Some("Alt, T, C"),
        "TE" => Some("Alt, T, E"),
        "TQ" => Some("Alt, T, Q"),
        "TY" => Some("Alt, T, Y"),
        "U" => Some("Alt, U"),
        "V" => Some("Alt, V"),
        "X" => Some("Alt, X"),
        _ => None,
    }
}

fn element(c: &Control, group: Group, parent: usize, video: bool, bar: &Bar) -> Element {
    let dropdown = group == Group::Bar && bar.is_dropdown(c.id);
    let (role, checked) = role_of(c, group, dropdown);
    let (mut name, accelerator) = spoken(c, video);
    if matches!(c.id, ControlId::HexValue | ControlId::RgbValue)
        && c.state != ControlState::Disabled
        && let Some((_, color)) = bar.ink.iter().find(|(id, _)| *id == c.id)
        && let Some(format) = snip_render::ColorFormat::of(c.id)
    {
        name = format!("{name} {}", format.write(*color, &mut [0; 24])).into();
    } else if c.id == ControlId::ColorFormat
        && let Some(item) = bar
            .menu
            .items
            .iter()
            .find(|i| i.state == ControlState::Checked)
    {
        name = format!("{name}, {}", item.tooltip).into();
    }
    let key = Key::Control(group, c.id);
    let expanded = (matches!(role, Role::ComboBox | Role::MenuButton) || c.id == ControlId::Frame)
        .then(|| bar.menu.open && bar.menu.button == c.id);
    Element {
        key,
        uid: key.uid(),
        parent: Some(parent),
        name,
        // `LiveAnnotationButton/AutomationProperties/Hint`.
        help: (c.id == ControlId::QuickMarkup).then_some("Use shortcut"),
        accelerator: accelerator
            .map(Cow::Borrowed)
            .or_else(|| bar.tool_shortcut(c.id).map(Cow::Owned)),
        access_key: (group != Group::Menu && bar.menu.button != ControlId::ColorFormat)
            .then(|| access_keys(c.id).and_then(access_key_text))
            .flatten(),
        role,
        checked,
        expanded,
        enabled: c.state != ControlState::Disabled,
        rect: c.rect,
    }
}

fn bar_element(key: Key, name: &'static str, rect: Rect) -> Element {
    Element {
        key,
        uid: key.uid(),
        parent: None,
        name: Cow::Borrowed(name),
        help: None,
        accelerator: None,
        access_key: None,
        role: Role::ToolBar,
        checked: None,
        expanded: None,
        enabled: true,
        rect,
    }
}

/// Pushes `bar`'s controls (and its open menu's items, under their button) as children of
/// a new tool bar element named `name`.
fn push_bar(out: &mut Vec<Element>, bar: &Bar, group: Group, name: &'static str, video: bool) {
    let parent = out.len();
    out.push(bar_element(Key::Bar(group), name, bar.rect));
    for c in bar
        .controls
        .iter()
        .filter(|c| !c.tooltip.is_empty() && c.id != ControlId::InstantRecordBadge)
    {
        let at = out.len();
        out.push(element(c, group, parent, video, bar));
        if group == Group::Bar && bar.menu.open && bar.menu.button == c.id {
            for item in &bar.menu.items {
                out.push(element(item, Group::Menu, at, video, bar));
            }
        }
    }
}

/// The tree of the overlay as `inputs` show it.
pub(crate) fn tree(inputs: &Inputs<'_>) -> Tree {
    let mut elements = Vec::new();
    if let Some(bar) = inputs.bar {
        let picker = bar.controls.iter().any(|c| c.id == ControlId::ColorFormat);
        let name = if picker {
            COLOR_PICKER_TOOLBAR
        } else {
            OVERLAY_TOOLBAR
        };
        push_bar(&mut elements, bar, Group::Bar, name, inputs.video);
    }
    if let Some(toolbar) = inputs.toolbar {
        let start = toolbar.controls.iter().any(|c| c.id == ControlId::RecStart);
        let name = if start {
            RECORDING_TOOLBAR
        } else {
            MARKUP_TOOLBAR
        };
        push_bar(&mut elements, toolbar, Group::Toolbar, name, inputs.video);
    }
    if let Some(w) = inputs.window {
        let key = Key::Window(w.id);
        elements.push(Element {
            key,
            uid: key.uid(),
            parent: None,
            // `WindowPlaceHolderAutomationName`.
            name: Cow::Owned(format!("{} button", snip_capture::title_of(w))),
            help: None,
            accelerator: None,
            access_key: None,
            role: Role::Placeholder,
            checked: None,
            expanded: None,
            enabled: true,
            rect: w.bounds,
        });
    }
    let tree = Tree {
        elements,
        focus: None,
        flyout_item: None,
        editor_window: false,
    };
    let menu = inputs.bar.filter(|b| b.menu.open);
    let focus = match (menu.and_then(|b| b.menu.highlight), inputs.focus) {
        (Some(item), _) => tree.find(Key::Control(Group::Menu, item)),
        (None, Some(id)) => tree
            .find(Key::Control(Group::Bar, id))
            .or_else(|| tree.find(Key::Control(Group::Toolbar, id))),
        (None, None) => inputs.window.and_then(|w| tree.find(Key::Window(w.id))),
    };
    Tree { focus, ..tree }
}

/// A selection's size, as announced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SelSize {
    pub width: u32,
    pub height: u32,
    /// A freeform shape's bounds.
    pub freeform: bool,
}

impl SelSize {
    /// What Narrator says (`SelectionAreaChanged`, `FreeformSelectionAreaChanged`).
    pub(crate) fn text(self) -> String {
        let SelSize {
            width,
            height,
            freeform,
        } = self;
        if freeform {
            format!("Freeform selection area changed dimensions to {width} and {height} pixels.")
        } else {
            format!("Selection area changed dimensions to {width} by {height} pixels.")
        }
    }
}

/// When the selection's size is announced: the first change at once, then at most once per
/// [`ANNOUNCE_EVERY`]; a change held back goes when the drag or the key ends
/// ([`SizeAnnouncer::settle`]), so a drag never floods Narrator and its last size is said.
#[derive(Debug, Clone, Default)]
pub(crate) struct SizeAnnouncer {
    said: Option<SelSize>,
    said_at: Option<Instant>,
    waiting: Option<SelSize>,
}

impl SizeAnnouncer {
    /// The size is `size` at `now` (`None`: nothing selected); what to say now, if anything.
    pub(crate) fn changed(&mut self, size: Option<SelSize>, now: Instant) -> Option<SelSize> {
        let Some(size) = size else {
            // A new selection is announced afresh.
            *self = SizeAnnouncer::default();
            return None;
        };
        if self.said == Some(size) {
            self.waiting = None;
            return None;
        }
        let due = self
            .said_at
            .is_none_or(|at| now.saturating_duration_since(at) >= ANNOUNCE_EVERY);
        if due {
            self.waiting = None;
            self.said = Some(size);
            self.said_at = Some(now);
            Some(size)
        } else {
            self.waiting = Some(size);
            None
        }
    }

    /// The drag or the key ended at `now`: the size held back, if any, to say now.
    pub(crate) fn settle(&mut self, now: Instant) -> Option<SelSize> {
        let size = self.waiting.take()?;
        self.said = Some(size);
        self.said_at = Some(now);
        Some(size)
    }
}

/// What one sync of the overlay brings.
pub(crate) struct View {
    pub tree: Tree,
    /// The overlay's windows and their bounds.
    pub windows: Vec<(isize, Rect)>,
    /// The selection's size, in the modes that announce it.
    pub size: Option<SelSize>,
    /// Keyboard selection runs.
    pub keyboard: bool,
    /// The Record side is selected; `None` without a session.
    pub video: Option<bool>,
}

/// What a provider asks the overlay to do (`wParam` of [`WM_UIA_ACT`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Act {
    /// Invoke: as Enter on the focused control.
    Press,
    /// Focus moves to it.
    Focus,
    /// Its menu opens.
    Expand,
    /// Its menu closes.
    Collapse,
    /// Toggle: switches a toggle button's checked state.
    Toggle,
}

impl Act {
    pub(crate) fn wparam(self) -> usize {
        match self {
            Act::Press => 0,
            Act::Focus => 1,
            Act::Expand => 2,
            Act::Collapse => 3,
            Act::Toggle => 4,
        }
    }

    /// The act of a [`WM_UIA_ACT`]'s `wParam`.
    pub(crate) fn of(w: usize) -> Option<Act> {
        Some(match w {
            0 => Act::Press,
            1 => Act::Focus,
            2 => Act::Expand,
            3 => Act::Collapse,
            4 => Act::Toggle,
            _ => return None,
        })
    }
}

/// The model the providers read.
#[derive(Default)]
struct Model {
    tree: Tree,
    windows: Vec<(isize, Rect)>,
}

impl Model {
    fn bounds(&self, hwnd: isize) -> Rect {
        self.windows
            .iter()
            .find(|(h, _)| *h == hwnd)
            .map(|(_, b)| *b)
            .unwrap_or_default()
    }
}

type Shared = Arc<Mutex<Model>>;

fn lock(shared: &Shared) -> windows::core::Result<MutexGuard<'_, Model>> {
    shared.lock().map_err(|_| Error::from(E_FAIL))
}

fn gone() -> Error {
    Error::from(HRESULT(UIA_E_ELEMENTNOTAVAILABLE as i32))
}

/// A null interface pointer returned with S_OK, as UI Automation reads "none".
fn none<T>() -> windows::core::Result<T> {
    Err(Error::empty())
}

fn variant_i4(v: i32) -> VARIANT {
    let mut var = VARIANT::default();
    // SAFETY: writing the tag and the matching field of a zeroed VARIANT.
    unsafe {
        let inner = &mut *var.Anonymous.Anonymous;
        inner.vt = VT_I4;
        inner.Anonymous.lVal = v;
    }
    var
}

fn variant_bool(v: bool) -> VARIANT {
    let mut var = VARIANT::default();
    // SAFETY: as in `variant_i4`.
    unsafe {
        let inner = &mut *var.Anonymous.Anonymous;
        inner.vt = VT_BOOL;
        inner.Anonymous.boolVal = if v { VARIANT_TRUE } else { VARIANT_FALSE };
    }
    var
}

/// A VARIANT holding a new BSTR, which the caller (UI Automation) frees.
fn variant_str(s: &str) -> VARIANT {
    let mut var = VARIANT::default();
    // SAFETY: as in `variant_i4`; the BSTR's ownership goes with the VARIANT (VARIANT has no
    // Drop here: the COM caller clears it).
    unsafe {
        let inner = &mut *var.Anonymous.Anonymous;
        inner.vt = VT_BSTR;
        inner.Anonymous.bstrVal = ManuallyDrop::new(BSTR::from(s));
    }
    var
}

fn post(hwnd: isize, action: usize, uid: i32) -> windows::core::Result<()> {
    // SAFETY: plain values; posting to a window that is gone fails harmlessly.
    unsafe {
        PostMessageW(
            Some(HWND(hwnd as *mut _)),
            WM_UIA_ACT,
            WPARAM(action),
            LPARAM(uid as isize),
        )
    }
}

fn uia_rect(r: Rect) -> UiaRect {
    UiaRect {
        left: f64::from(r.left),
        top: f64::from(r.top),
        width: f64::from(r.right - r.left),
        height: f64::from(r.bottom - r.top),
    }
}

/// The runtime id of a fragment element: `UiaAppendRuntimeId` and its own number.
fn runtime_id(uid: i32) -> windows::core::Result<*mut SAFEARRAY> {
    // SAFETY: a new vector of two VT_I4, filled by index; destroyed again if filling fails.
    // UI Automation takes ownership of the array returned.
    unsafe {
        let sa = SafeArrayCreateVector(VT_I4, 0, 2);
        if sa.is_null() {
            return Err(E_OUTOFMEMORY.into());
        }
        let parts = [UiaAppendRuntimeId as i32, uid];
        for (i, part) in parts.iter().enumerate() {
            let index = i as i32;
            if let Err(e) = SafeArrayPutElement(sa, &index, (part as *const i32).cast()) {
                let _ = SafeArrayDestroy(sa);
                return Err(e);
            }
        }
        Ok(sa)
    }
}

fn node(shared: &Shared, hwnd: isize, uid: i32) -> Node {
    Node {
        shared: Arc::clone(shared),
        hwnd,
        uid,
    }
}

fn root(shared: &Shared, hwnd: isize) -> Root {
    Root {
        shared: Arc::clone(shared),
        hwnd,
    }
}

/// An overlay window: the fragment root.
#[implement(
    IRawElementProviderSimple,
    IRawElementProviderFragment,
    IRawElementProviderFragmentRoot,
    IWindowProvider
)]
struct Root {
    shared: Shared,
    hwnd: isize,
}

/// One element below a root.
#[implement(
    IRawElementProviderSimple,
    IRawElementProviderFragment,
    IInvokeProvider,
    IToggleProvider,
    IRangeValueProvider,
    IExpandCollapseProvider
)]
struct Node {
    shared: Shared,
    /// The window whose root it hangs from.
    hwnd: isize,
    uid: i32,
}

impl IRawElementProviderSimple_Impl for Root_Impl {
    fn ProviderOptions(&self) -> windows::core::Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider)
    }

    fn GetPatternProvider(&self, pattern: UIA_PATTERN_ID) -> windows::core::Result<IUnknown> {
        if pattern == UIA_WindowPatternId && !lock(&self.shared)?.tree.is_editor() {
            Ok(self.to_interface::<IWindowProvider>().into())
        } else {
            none()
        }
    }

    fn GetPropertyValue(&self, property: UIA_PROPERTY_ID) -> windows::core::Result<VARIANT> {
        Ok(match property {
            UIA_ControlTypePropertyId => variant_i4(UIA_WindowControlTypeId.0),
            UIA_HelpTextPropertyId if !lock(&self.shared)?.tree.is_editor() => {
                variant_str(SELECTION_PANE_HELP)
            }
            // The rest (its name, the window's title) from the window.
            _ => VARIANT::default(),
        })
    }

    fn HostRawElementProvider(&self) -> windows::core::Result<IRawElementProviderSimple> {
        // SAFETY: a plain call with the window's handle.
        unsafe { UiaHostProviderFromHwnd(HWND(self.hwnd as *mut _)) }
    }
}

impl IRawElementProviderFragment_Impl for Root_Impl {
    fn Navigate(
        &self,
        direction: NavigateDirection,
    ) -> windows::core::Result<IRawElementProviderFragment> {
        let m = lock(&self.shared)?;
        let top = m.tree.children(None, m.bounds(self.hwnd));
        let to = match direction {
            NavigateDirection_FirstChild => top.first(),
            NavigateDirection_LastChild => top.last(),
            // Parent and siblings: the window's own provider's.
            _ => None,
        };
        match to.map(|&i| m.tree.elements[i].uid) {
            Some(uid) => Ok(node(&self.shared, self.hwnd, uid).into()),
            None => none(),
        }
    }

    fn GetRuntimeId(&self) -> windows::core::Result<*mut SAFEARRAY> {
        // A root hosted in a window takes the window's.
        Ok(std::ptr::null_mut())
    }

    fn BoundingRectangle(&self) -> windows::core::Result<UiaRect> {
        let m = lock(&self.shared)?;
        Ok(uia_rect(m.bounds(self.hwnd)))
    }

    fn GetEmbeddedFragmentRoots(&self) -> windows::core::Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }

    fn SetFocus(&self) -> windows::core::Result<()> {
        Ok(())
    }

    fn FragmentRoot(&self) -> windows::core::Result<IRawElementProviderFragmentRoot> {
        Ok(self.to_interface())
    }
}

impl IRawElementProviderFragmentRoot_Impl for Root_Impl {
    fn ElementProviderFromPoint(
        &self,
        x: f64,
        y: f64,
    ) -> windows::core::Result<IRawElementProviderFragment> {
        let m = lock(&self.shared)?;
        let p = Point {
            x: x.floor() as i32,
            y: y.floor() as i32,
        };
        match m.tree.hit(p, m.bounds(self.hwnd)) {
            Some(i) => Ok(node(&self.shared, self.hwnd, m.tree.elements[i].uid).into()),
            None => none(),
        }
    }

    fn GetFocus(&self) -> windows::core::Result<IRawElementProviderFragment> {
        let m = lock(&self.shared)?;
        let mine = m
            .tree
            .focus
            .filter(|&i| m.tree.window_of(i, &m.windows) == Some(self.hwnd));
        match mine {
            Some(i) => Ok(node(&self.shared, self.hwnd, m.tree.elements[i].uid).into()),
            None => none(),
        }
    }
}

impl IWindowProvider_Impl for Root_Impl {
    fn SetVisualState(&self, _state: WindowVisualState) -> windows::core::Result<()> {
        Ok(())
    }

    fn Close(&self) -> windows::core::Result<()> {
        // SAFETY: plain values; the overlay closes as Alt+F4 closes it.
        unsafe {
            PostMessageW(
                Some(HWND(self.hwnd as *mut _)),
                WM_CLOSE,
                WPARAM(0),
                LPARAM(0),
            )
        }
    }

    fn WaitForInputIdle(&self, _milliseconds: i32) -> windows::core::Result<BOOL> {
        Ok(true.into())
    }

    fn CanMaximize(&self) -> windows::core::Result<BOOL> {
        Ok(false.into())
    }

    fn CanMinimize(&self) -> windows::core::Result<BOOL> {
        Ok(false.into())
    }

    fn IsModal(&self) -> windows::core::Result<BOOL> {
        Ok(false.into())
    }

    fn WindowVisualState(&self) -> windows::core::Result<WindowVisualState> {
        Ok(WindowVisualState_Normal)
    }

    fn WindowInteractionState(&self) -> windows::core::Result<WindowInteractionState> {
        Ok(WindowInteractionState_Running)
    }

    fn IsTopmost(&self) -> windows::core::Result<BOOL> {
        Ok(true.into())
    }
}

impl Node_Impl {
    /// This element as the model has it now, and the model.
    fn with<R>(&self, f: impl FnOnce(&Model, usize) -> R) -> windows::core::Result<R> {
        let m = lock(&self.shared)?;
        let i = m.tree.by_uid(self.uid).ok_or_else(gone)?;
        Ok(f(&m, i))
    }

    fn act(&self, act: Act) -> windows::core::Result<()> {
        self.request(act.wparam())
    }

    fn request(&self, action: usize) -> windows::core::Result<()> {
        let enabled = self.with(|m, i| m.tree.elements[i].enabled)?;
        if !enabled {
            return Err(Error::from(HRESULT(UIA_E_ELEMENTNOTENABLED as i32)));
        }
        post(self.hwnd, action, self.uid)
    }
}

impl IRawElementProviderSimple_Impl for Node_Impl {
    fn ProviderOptions(&self) -> windows::core::Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider)
    }

    fn GetPatternProvider(&self, pattern: UIA_PATTERN_ID) -> windows::core::Result<IUnknown> {
        let (role, expands) = self.with(|m, i| {
            let e = &m.tree.elements[i];
            (e.role, e.expanded.is_some())
        })?;
        let invokes = matches!(role, Role::Button | Role::MenuItem);
        let toggles = role == Role::Toggle;
        match pattern {
            UIA_RangeValuePatternId if matches!(role, Role::Slider(..)) => {
                Ok(self.to_interface::<IRangeValueProvider>().into())
            }
            UIA_InvokePatternId if invokes => Ok(self.to_interface::<IInvokeProvider>().into()),
            UIA_TogglePatternId if toggles => Ok(self.to_interface::<IToggleProvider>().into()),
            UIA_ExpandCollapsePatternId if expands => {
                Ok(self.to_interface::<IExpandCollapseProvider>().into())
            }
            _ => none(),
        }
    }

    fn GetPropertyValue(&self, property: UIA_PROPERTY_ID) -> windows::core::Result<VARIANT> {
        self.with(|m, i| {
            let e = &m.tree.elements[i];
            match property {
                UIA_ControlTypePropertyId => variant_i4(e.role.control_type().0),
                UIA_NamePropertyId => variant_str(&e.name),
                UIA_HelpTextPropertyId => e.help.map(variant_str).unwrap_or_default(),
                UIA_AcceleratorKeyPropertyId => e
                    .accelerator
                    .as_deref()
                    .map(variant_str)
                    .unwrap_or_default(),
                UIA_AccessKeyPropertyId => e.access_key.map(variant_str).unwrap_or_default(),
                UIA_AutomationIdPropertyId => variant_str(&automation_id(e.key)),
                UIA_IsEnabledPropertyId => variant_bool(e.enabled),
                UIA_IsKeyboardFocusablePropertyId => variant_bool(e.role.focusable() && e.enabled),
                UIA_HasKeyboardFocusPropertyId => variant_bool(m.tree.focus == Some(i)),
                _ => VARIANT::default(),
            }
        })
    }

    fn HostRawElementProvider(&self) -> windows::core::Result<IRawElementProviderSimple> {
        // Not hosted in a window of its own.
        none()
    }
}

/// A stable automation id: the key as written ("Control(Bar, Close)").
fn automation_id(key: Key) -> String {
    format!("{key:?}")
}

impl IRawElementProviderFragment_Impl for Node_Impl {
    fn Navigate(
        &self,
        direction: NavigateDirection,
    ) -> windows::core::Result<IRawElementProviderFragment> {
        enum To {
            Root,
            Uid(i32),
            Nothing,
        }
        let to = self.with(|m, i| {
            let t = &m.tree;
            let bounds = m.bounds(self.hwnd);
            let parent = t.elements[i].parent;
            let pick = |j: Option<&usize>| j.map_or(To::Nothing, |&j| To::Uid(t.elements[j].uid));
            match direction {
                NavigateDirection_Parent => parent.map_or(To::Root, |p| To::Uid(t.elements[p].uid)),
                NavigateDirection_NextSibling | NavigateDirection_PreviousSibling => {
                    let siblings = t.children(parent, bounds);
                    let at = siblings.iter().position(|&j| j == i);
                    let next = match (at, direction == NavigateDirection_NextSibling) {
                        (Some(k), true) => siblings.get(k + 1),
                        (Some(k), false) => k.checked_sub(1).and_then(|k| siblings.get(k)),
                        (None, _) => None,
                    };
                    pick(next)
                }
                NavigateDirection_FirstChild => pick(t.children(Some(i), bounds).first()),
                NavigateDirection_LastChild => pick(t.children(Some(i), bounds).last()),
                _ => To::Nothing,
            }
        })?;
        match to {
            To::Root => Ok(root(&self.shared, self.hwnd).into()),
            To::Uid(uid) => Ok(node(&self.shared, self.hwnd, uid).into()),
            To::Nothing => none(),
        }
    }

    fn GetRuntimeId(&self) -> windows::core::Result<*mut SAFEARRAY> {
        runtime_id(self.uid)
    }

    fn BoundingRectangle(&self) -> windows::core::Result<UiaRect> {
        self.with(|m, i| uia_rect(m.tree.elements[i].rect))
    }

    fn GetEmbeddedFragmentRoots(&self) -> windows::core::Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }

    fn SetFocus(&self) -> windows::core::Result<()> {
        self.act(Act::Focus)
    }

    fn FragmentRoot(&self) -> windows::core::Result<IRawElementProviderFragmentRoot> {
        Ok(root(&self.shared, self.hwnd).into())
    }
}

impl IInvokeProvider_Impl for Node_Impl {
    fn Invoke(&self) -> windows::core::Result<()> {
        self.act(Act::Press)
    }
}

/// Disjoint from Act values, carrying a whole slider value by copy.
pub(crate) const SET_RANGE: usize = 0x100;

impl Node_Impl {
    fn range(&self) -> windows::core::Result<(u8, u8, u8)> {
        match self.with(|m, i| m.tree.elements[i].role)? {
            Role::Slider(v, max, min) => Ok((v, max, min)),
            _ => Err(gone()),
        }
    }
}

impl IRangeValueProvider_Impl for Node_Impl {
    fn SetValue(&self, val: f64) -> windows::core::Result<()> {
        let (_, max, min) = self.range()?;
        if !(f64::from(min)..=f64::from(max)).contains(&val) {
            return Err(Error::from(windows::Win32::Foundation::E_INVALIDARG));
        }
        self.request(SET_RANGE + val.round() as usize)
    }
    fn Value(&self) -> windows::core::Result<f64> {
        Ok(f64::from(self.range()?.0))
    }
    fn Maximum(&self) -> windows::core::Result<f64> {
        Ok(f64::from(self.range()?.1))
    }
    fn Minimum(&self) -> windows::core::Result<f64> {
        Ok(f64::from(self.range()?.2))
    }
    fn LargeChange(&self) -> windows::core::Result<f64> {
        Ok(10.)
    }
    fn SmallChange(&self) -> windows::core::Result<f64> {
        Ok(1.)
    }
    fn IsReadOnly(&self) -> windows::core::Result<BOOL> {
        Ok(BOOL(0))
    }
}

impl IToggleProvider_Impl for Node_Impl {
    fn Toggle(&self) -> windows::core::Result<()> {
        self.act(Act::Toggle)
    }

    fn ToggleState(&self) -> windows::core::Result<ToggleState> {
        self.with(|m, i| match m.tree.elements[i].checked {
            Some(true) => ToggleState_On,
            _ => ToggleState_Off,
        })
    }
}

impl IExpandCollapseProvider_Impl for Node_Impl {
    fn Expand(&self) -> windows::core::Result<()> {
        self.act(Act::Expand)
    }

    fn Collapse(&self) -> windows::core::Result<()> {
        self.act(Act::Collapse)
    }

    fn ExpandCollapseState(&self) -> windows::core::Result<ExpandCollapseState> {
        self.with(|m, i| match m.tree.elements[i].expanded {
            Some(true) => ExpandCollapseState_Expanded,
            _ => ExpandCollapseState_Collapsed,
        })
    }
}

/// A toggle or expand state that changed, to raise as a property change.
struct StateChange {
    uid: i32,
    window: isize,
    property: UIA_PROPERTY_ID,
    before: i32,
    now: i32,
}

/// What the last sync told the clients, to raise events only for what changed.
#[derive(Debug, Default)]
struct Said {
    focus: Option<Key>,
    keyboard: bool,
    video: Option<bool>,
}

/// The overlay's UI Automation: its windows' roots, once asked for, and the events.
#[derive(Default)]
pub(crate) struct Uia {
    shared: Shared,
    /// The windows a client asked for, with their roots.
    roots: Vec<(isize, IRawElementProviderSimple)>,
    said: Said,
    sizes: SizeAnnouncer,
    /// Whether a client still listens, asked again at most every [`LISTEN_RECHECK`].
    gate: ListenGate,
    /// A session was open at the last [`Uia::keep`]: the next one's start asks again.
    session_open: bool,
}

/// How long the answer of `UiaClientsAreListening` is trusted: the model is rebuilt per
/// message only while a client listens, and dropped once none does.
pub(crate) const LISTEN_RECHECK: Duration = Duration::from_secs(1);

/// Whether the overlay keeps its model ([`Uia::keep`]): many programs ask for an object
/// once (input methods, voice access, tools) and never listen. A client that asks counts as
/// listening until the next check; the check runs at each session's start and then at most
/// every [`LISTEN_RECHECK`].
#[derive(Debug, Clone, Default)]
pub(crate) struct ListenGate {
    /// When a client was last known to listen (or asked); `None`: check at the next sync.
    trusted_since: Option<Instant>,
}

impl ListenGate {
    /// A client asked for a root at `now`.
    pub(crate) fn asked(&mut self, now: Instant) {
        self.trusted_since = Some(now);
    }

    /// The next [`ListenGate::keep`] asks again (a session starts).
    pub(crate) fn recheck(&mut self) {
        self.trusted_since = None;
    }

    /// Whether to keep the model at `now`; `listening` is called only when the last answer
    /// is older than [`LISTEN_RECHECK`].
    pub(crate) fn keep(&mut self, now: Instant, listening: impl FnOnce() -> bool) -> bool {
        if let Some(at) = self.trusted_since
            && now.saturating_duration_since(at) < LISTEN_RECHECK
        {
            return true;
        }
        if listening() {
            self.trusted_since = Some(now);
            true
        } else {
            self.trusted_since = None;
            false
        }
    }
}

impl Uia {
    /// Whether a client has asked for a root: until then the overlay keeps no model.
    pub(crate) fn served(&self) -> bool {
        !self.roots.is_empty()
    }

    /// A `WM_GETOBJECT` to window `hwnd`: for UI Automation's root id, makes its root (once)
    /// and returns true; the overlay then syncs the model and calls [`Uia::answer`].
    pub(crate) fn asked(&mut self, hwnd: HWND, lp: LPARAM) -> bool {
        if lp.0 as i32 != UiaRootObjectId {
            return false;
        }
        let h = hwnd.0 as isize;
        self.gate.asked(Instant::now());
        if !self.roots.iter().any(|(w, _)| *w == h) {
            let r: IRawElementProviderSimple = root(&self.shared, h).into();
            self.roots.push((h, r));
        }
        true
    }

    /// The answer to the `WM_GETOBJECT` [`Uia::asked`] took.
    pub(crate) fn answer(&self, hwnd: HWND, wp: WPARAM, lp: LPARAM) -> LRESULT {
        let h = hwnd.0 as isize;
        let Some((_, r)) = self.roots.iter().find(|(w, _)| *w == h) else {
            return LRESULT(0);
        };
        // SAFETY: the message's own parameters, with a live provider for this window.
        unsafe { UiaReturnRawElementProvider(hwnd, wp, lp, r) }
    }

    /// Window `hwnd` is about to be destroyed: its root is disconnected and UI Automation
    /// lets go of it.
    pub(crate) fn forget(&mut self, hwnd: HWND) {
        let h = hwnd.0 as isize;
        let Some(at) = self.roots.iter().position(|(w, _)| *w == h) else {
            return;
        };
        let (_, r) = self.roots.remove(at);
        // SAFETY: our own provider and window; the documented release on destruction.
        unsafe {
            let _ = UiaDisconnectProvider(&r);
            UiaReturnRawElementProvider(hwnd, WPARAM(0), LPARAM(0), None);
        }
    }

    /// Whether to keep syncing at `now` (`session_open`: an overlay session is open). When no
    /// client listens any more, every root is let go and the model emptied: the next
    /// `WM_GETOBJECT` makes them again.
    pub(crate) fn keep(&mut self, now: Instant, session_open: bool) -> bool {
        if session_open && !self.session_open {
            self.gate.recheck();
        }
        self.session_open = session_open;
        if self.gate.keep(now, || {
            // SAFETY: a plain call.
            unsafe { UiaClientsAreListening() }.as_bool()
        }) {
            return true;
        }
        for (h, _) in self.roots.clone() {
            self.forget(HWND(h as *mut _));
        }
        if let Ok(mut m) = self.shared.lock() {
            *m = Model::default();
        }
        self.said = Said::default();
        self.sizes = SizeAnnouncer::default();
        false
    }

    /// The window id last announced as focused in Window mode, if any.
    pub(crate) fn focused_window_id(&self) -> Option<u64> {
        match self.said.focus {
            Some(Key::Window(id)) => Some(id),
            _ => None,
        }
    }

    /// Announces the selection size during a pointer drag at most once per [`ANNOUNCE_EVERY`],
    /// without rebuilding the element tree or locking the shared model.
    pub(crate) fn update_size(&mut self, size: Option<SelSize>, now: Instant) {
        let Some(s) = self.sizes.changed(size, now) else {
            return;
        };
        let Some((_, r)) = self.roots.first() else {
            return;
        };
        notify(
            r,
            &s.text(),
            NotificationKind_Other,
            NotificationProcessing_MostRecent,
            "SelectionAreaChanged",
        );
    }

    /// The key of the element `uid` names now, for a [`WM_UIA_ACT`].
    pub(crate) fn key_of(&self, uid: i32) -> Option<Key> {
        let m = self.shared.lock().ok()?;
        m.tree.by_uid(uid).map(|i| m.tree.elements[i].key)
    }

    #[cfg(test)]
    pub(crate) fn toggle_provider(&self, hwnd: HWND, uid: i32) -> IToggleProvider {
        use windows::core::Interface;
        let simple: IRawElementProviderSimple = node(&self.shared, hwnd.0 as isize, uid).into();
        // SAFETY: Node_Impl::GetPatternProvider returns a live IToggleProvider when supported.
        unsafe { simple.GetPatternProvider(UIA_TogglePatternId) }
            .unwrap()
            .cast()
            .unwrap()
    }

    #[cfg(test)]
    pub(crate) fn expand_collapse_provider(&self, hwnd: HWND, uid: i32) -> IExpandCollapseProvider {
        use windows::core::Interface;
        let simple: IRawElementProviderSimple = node(&self.shared, hwnd.0 as isize, uid).into();
        // SAFETY: Node_Impl::GetPatternProvider returns a live IExpandCollapseProvider when supported.
        unsafe { simple.GetPatternProvider(UIA_ExpandCollapsePatternId) }
            .unwrap()
            .cast()
            .unwrap()
    }

    /// The overlay as it is now (`settle`: a drag or a key just ended). The model takes
    /// it; while a client listens, the changes since the last sync are raised.
    pub(crate) fn update(&mut self, view: View, now: Instant, settle: bool) {
        let View {
            tree,
            windows,
            size,
            keyboard,
            video,
        } = view;
        let in_flyout = tree.flyout_item.is_some();
        // Swap the model and compute event diffs in a single lock acquisition; release the
        // mutex before raising any UIA event (callbacks may re-enter providers on this thread).
        let any_root = self.roots.first().map(|&(h, _)| h);
        let (focus, changed, main, item) = {
            let Ok(mut m) = self.shared.lock() else {
                return;
            };
            m.windows = windows;
            let old = std::mem::replace(&mut m.tree, tree);
            let Some(any_root) = any_root else {
                return;
            };
            let t = &m.tree;
            let focus = t.focus.map(|i| {
                let w = t.window_of(i, &m.windows).unwrap_or(any_root);
                (t.elements[i].key, t.elements[i].uid, w)
            });
            // Toggle and expand states that changed on elements still there.
            let mut changed = Vec::new();
            for (i, e) in t.elements.iter().enumerate() {
                let Some(o) = old.elements.iter().find(|o| o.key == e.key) else {
                    continue;
                };
                let w = t.window_of(i, &m.windows).unwrap_or(any_root);
                let pairs = [
                    (UIA_ToggleToggleStatePropertyId, o.checked, e.checked),
                    (
                        UIA_ExpandCollapseExpandCollapseStatePropertyId,
                        o.expanded,
                        e.expanded,
                    ),
                ];
                for (id, before, now) in pairs {
                    if before != now {
                        changed.push(StateChange {
                            uid: e.uid,
                            window: w,
                            property: id,
                            before: i32::from(before == Some(true)),
                            now: i32::from(now == Some(true)),
                        });
                    }
                }
            }
            let main = m
                .windows
                .iter()
                .find(|(h, _)| self.roots.iter().any(|(r, _)| r == h))
                .map_or(any_root, |(h, _)| *h);
            let item = t
                .flyout_item
                .as_ref()
                .filter(|_| t.flyout_item != old.flyout_item)
                .cloned();
            (focus, changed, main, item)
        };
        let Some(any_root) = any_root else {
            return;
        };
        let note_root = |w: isize| {
            self.roots
                .iter()
                .find(|(h, _)| *h == w)
                .or(self.roots.first())
                .map(|(_, r)| r.clone())
        };
        for c in changed {
            let simple: IRawElementProviderSimple = node(&self.shared, c.window, c.uid).into();
            // ToggleState and ExpandCollapseState: On and Expanded are 1, Off and Collapsed 0.
            raise_property(&simple, c.property, variant_i4(c.before), variant_i4(c.now));
        }
        let focus_key = focus.map(|(k, _, _)| k);
        if in_flyout {
            // The ring moves inside the flyout. Announce its owner again on return.
            self.said.focus = None;
            if let Some(text) = item
                && let Some(r) = note_root(main)
            {
                notify(
                    &r,
                    &text,
                    NotificationKind_Other,
                    NotificationProcessing_MostRecent,
                    "FlyoutItem",
                );
            }
        } else if focus_key != self.said.focus {
            self.said.focus = focus_key;
            let simple: Option<IRawElementProviderSimple> = match focus {
                Some((_, uid, w)) => Some(node(&self.shared, w, uid).into()),
                // Back on the selection: the window itself.
                None => note_root(any_root),
            };
            if let Some(p) = simple {
                // SAFETY: a provider of ours.
                let raised =
                    unsafe { UiaRaiseAutomationEvent(&p, UIA_AutomationFocusChangedEventId) };
                if let Err(e) = raised {
                    debug!("uia: focus event: {e}");
                }
            }
        }
        let Some(r) = note_root(main) else { return };
        if video.is_some() && video != self.said.video && self.said.video.is_some() {
            let text = if video == Some(true) {
                CAPTURE_MODE_RECORDING
            } else {
                CAPTURE_MODE_SNIPPING
            };
            notify(
                &r,
                text,
                NotificationKind_ActionCompleted,
                NotificationProcessing_MostRecent,
                "CaptureModeSwitched",
            );
        }
        self.said.video = video;
        if keyboard && !self.said.keyboard {
            notify(
                &r,
                KEYBOARD_SNIPPING_ACTIVATED,
                NotificationKind_ActionCompleted,
                NotificationProcessing_ImportantMostRecent,
                "KeyboardSnippingActivated",
            );
        }
        self.said.keyboard = keyboard;
        let mut say = self.sizes.changed(size, now);
        if settle && let Some(s) = self.sizes.settle(now) {
            say = Some(s);
        }
        if let Some(s) = say {
            notify(
                &r,
                &s.text(),
                NotificationKind_Other,
                NotificationProcessing_MostRecent,
                "SelectionAreaChanged",
            );
        }
    }
}

fn raise_property(p: &IRawElementProviderSimple, id: UIA_PROPERTY_ID, old: VARIANT, new: VARIANT) {
    // SAFETY: a provider of ours; plain VT_I4 values.
    if let Err(e) = unsafe { UiaRaiseAutomationPropertyChangedEvent(p, id, &old, &new) } {
        debug!("uia: property event: {e}");
    }
}

fn notify(
    p: &IRawElementProviderSimple,
    text: &str,
    kind: NotificationKind,
    processing: NotificationProcessing,
    activity: &str,
) {
    // SAFETY: a provider of ours; the strings live through the call.
    let raised = unsafe {
        UiaRaiseNotificationEvent(
            p,
            kind,
            processing,
            &BSTR::from(text),
            &BSTR::from(activity),
        )
    };
    if let Err(e) = raised {
        debug!("uia: notification: {e}");
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use snip_draw::{Tool, default_style};
    use snip_geometry::{Mode, Monitor, MonitorId};
    use snip_render::{RecordAction, TextTools, ToolbarKind, capture_bar, markup_toolbar};

    use super::*;

    fn monitor() -> Monitor {
        Monitor {
            id: MonitorId(1),
            bounds: Rect {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            scale_percent: 100,
            hdr: false,
        }
    }

    fn inputs<'a>(bar: Option<&'a Bar>, toolbar: Option<&'a Bar>, video: bool) -> Inputs<'a> {
        Inputs {
            bar,
            video,
            toolbar,
            focus: None,
            window: None,
        }
    }

    fn names(t: &Tree) -> Vec<&str> {
        t.elements.iter().map(|e| e.name.as_ref()).collect()
    }

    fn get<'a>(t: &'a Tree, name: &str) -> &'a Element {
        t.elements.iter().find(|e| e.name == name).unwrap()
    }

    #[test]
    fn accessibility_picker_reads_the_displayed_colour_and_format() {
        use snip_render::{ColorFormat, color_picker_bar};
        for (format, value, label) in [
            (
                ColorFormat::Hex,
                "Copy #123456",
                "Default colour format, HEX",
            ),
            (
                ColorFormat::Rgb,
                "Copy rgb(18, 52, 86)",
                "Default colour format, RGB",
            ),
        ] {
            let bar = color_picker_bar(&monitor(), [86, 52, 18, 255], format, false);
            let t = tree(&inputs(Some(&bar), None, false));
            assert!(names(&t).contains(&value), "{:?}", names(&t));
            assert_eq!(get(&t, label).expanded, Some(false));
            assert_eq!(get(&t, "Close").access_key, None);
            let live = color_picker_bar(&monitor(), [0; 4], format, false);
            let t = tree(&inputs(Some(&live), None, false));
            assert!(!get(&t, "Copy").enabled);
        }
    }

    #[test]
    fn flyout_focus_reports_the_current_value_and_switch_state() {
        use snip_render::{FlyoutKind, flyout};
        let bounds = monitor().bounds;
        let make = |kind| flyout(kind, Rect::default(), bounds, 100, &default_style());
        let mut t = Tree::default();
        let mut pen = make(FlyoutKind::Pen);
        pen.slider.as_mut().unwrap().value = 7.;
        t.flyout(&pen, Some(ControlId::Thickness));
        assert_eq!(t.flyout_item.as_deref(), Some("Thickness, 7 pixels"));
        let mut redact = make(FlyoutKind::Redact {
            emails: true,
            phones: false,
        });
        let id = ControlId::RedactEmails;
        t.flyout(&redact, Some(id));
        assert_eq!(t.flyout_item.as_deref(), Some("Redact email addresses, on"));
        assert_eq!(redact.toggle(id), Some(false));
        t.flyout(&redact, Some(id));
        assert_eq!(
            t.flyout_item.as_deref(),
            Some("Redact email addresses, off")
        );
    }

    #[test]
    fn the_capture_bar_reads_with_the_sheets_names_roles_states_and_bounds() {
        let bar = capture_bar(&monitor(), Mode::Rectangle, true, true, false, false);
        let t = tree(&inputs(Some(&bar), None, false));
        assert_eq!(
            names(&t),
            [
                OVERLAY_TOOLBAR,
                "Screenshot Area Drop-down Menu",
                "Screenshot",
                "Record",
                "Quick mark-up",
                "More tools",
                "Close",
            ]
        );
        let toolbar = &t.elements[0];
        assert_eq!(
            (toolbar.role, toolbar.parent, toolbar.rect),
            (Role::ToolBar, None, bar.rect)
        );
        assert!(t.elements[1..].iter().all(|e| e.parent == Some(0)));
        let mode = get(&t, "Screenshot Area Drop-down Menu");
        assert_eq!((mode.role, mode.expanded), (Role::ComboBox, Some(false)));
        assert_eq!(mode.access_key, Some("Alt, A"));
        let quick = get(&t, "Quick mark-up");
        assert_eq!((quick.role, quick.checked), (Role::Toggle, Some(true)));
        assert_eq!(quick.accelerator.as_deref(), Some("Ctrl + E"));
        assert_eq!(quick.help, Some("Use shortcut"));
        assert_eq!(get(&t, "Screenshot").checked, Some(true));
        assert_eq!(get(&t, "Record").checked, Some(false));
        assert_eq!(get(&t, "More tools").role, Role::MenuButton);
        let close = get(&t, "Close");
        let drawn = bar
            .controls
            .iter()
            .find(|c| c.id == ControlId::Close)
            .unwrap();
        assert_eq!((close.role, close.rect), (Role::Button, drawn.rect));
        assert_eq!(close.accelerator.as_deref(), Some("Esc"));
        assert_eq!(close.access_key, Some("Alt, X"));
        assert_eq!(t.focus, None);
    }

    #[test]
    fn a_tool_that_opens_from_anywhere_says_its_key() {
        let keys = snip_render::ToolKeys {
            text_extractor: vec!["Win".into(), "Shift".into(), "T".into()],
            color_picker: Vec::new(),
        };
        let bar = capture_bar(&monitor(), Mode::Rectangle, true, false, false, true)
            .with_tool_keys(&std::sync::Arc::new(keys), &monitor());
        let t = tree(&inputs(Some(&bar), None, false));
        let tool = get(&t, "Text extractor");
        assert_eq!(tool.accelerator.as_deref(), Some("Win + Shift + T"));
        assert_eq!(get(&t, "More tools").accelerator, None);
    }

    #[test]
    fn the_record_side_names_its_drop_down_and_close_as_the_sheet_does() {
        let bar = capture_bar(&monitor(), Mode::Rectangle, false, true, true, false);
        let t = tree(&inputs(Some(&bar), None, true));
        assert_eq!(
            names(&t),
            [
                OVERLAY_TOOLBAR,
                "Recording Area Drop-down Menu",
                "Screenshot",
                "Record",
                "Cancel recording",
            ]
        );
        assert_eq!(
            get(&t, "Cancel recording").accelerator.as_deref(),
            Some("Esc")
        );
    }

    #[test]
    fn the_open_menu_hangs_under_its_button_and_its_highlight_has_the_focus() {
        let mut bar = capture_bar(&monitor(), Mode::Window, false, false, false, false);
        bar.menu.open = true;
        bar.menu.highlight = Some(ControlId::ModeFullScreen);
        let mut i = inputs(Some(&bar), None, false);
        i.focus = Some(ControlId::ModeMenu);
        let t = tree(&i);
        let button = t
            .find(Key::Control(Group::Bar, ControlId::ModeMenu))
            .unwrap();
        assert_eq!(t.elements[button].expanded, Some(true));
        let items: Vec<&str> = t
            .children(Some(button), Rect::default())
            .iter()
            .map(|&j| t.elements[j].name.as_ref())
            .collect();
        assert_eq!(items, ["Rectangle", "Window", "Full screen", "Freeform"]);
        assert_eq!(get(&t, "Window").checked, Some(true));
        assert_eq!(get(&t, "Window").role, Role::MenuItem);
        assert_eq!(
            t.focus,
            t.find(Key::Control(Group::Menu, ControlId::ModeFullScreen))
        );
    }

    #[test]
    fn the_quick_markup_toolbar_reads_each_button_and_follows_the_focus() {
        let bar = capture_bar(&monitor(), Mode::Rectangle, true, false, false, false);
        let toolbar = markup_toolbar(
            ToolbarKind::Overlay,
            100,
            Tool::Pen,
            &default_style(),
            false,
            true,
            TextTools::Hidden,
            RecordAction::Hidden,
        );
        let mut i = inputs(Some(&bar), Some(&toolbar), false);
        i.focus = Some(ControlId::Undo);
        let t = tree(&i);
        let top = t.find(Key::Bar(Group::Toolbar)).unwrap();
        let buttons: Vec<&str> = t
            .children(Some(top), Rect::default())
            .iter()
            .map(|&j| t.elements[j].name.as_ref())
            .collect();
        assert_eq!(
            buttons,
            [
                "Select",
                "Ballpoint pen",
                "Highlighter",
                "Eraser",
                "Shapes",
                "Add text",
                "Blur",
                "Undo",
                "Redo",
                "Pin to screen",
                "Copy",
                "Save as",
                "Discard screenshot",
            ]
        );
        assert_eq!(t.elements[top].name, MARKUP_TOOLBAR);
        let pen = get(&t, "Ballpoint pen");
        assert_eq!((pen.role, pen.checked), (Role::Toggle, Some(true)));
        assert_eq!(pen.access_key, Some("Alt, B"));
        assert_eq!(get(&t, "Pin to screen").access_key, Some("Alt, I"));
        assert_eq!(get(&t, "Eraser").access_key, Some("Alt, E, R"));
        let add_text = get(&t, "Add text");
        assert_eq!(
            (add_text.role, add_text.checked),
            (Role::Toggle, Some(false))
        );
        assert_eq!(add_text.access_key, Some("Alt, T, A"));
        assert_eq!(get(&t, "Highlighter").checked, Some(false));
        let undo = get(&t, "Undo");
        assert_eq!(
            (undo.enabled, undo.accelerator.as_deref()),
            (false, Some("Ctrl + Z"))
        );
        assert!(get(&t, "Redo").enabled);
        assert_eq!(get(&t, "Copy").accelerator.as_deref(), Some("Ctrl + C"));
        assert_eq!(
            t.focus,
            t.find(Key::Control(Group::Toolbar, ControlId::Undo))
        );
    }

    #[test]
    fn unified_overlay_toolbar_exposes_start_recording_to_narrator() {
        let bar = capture_bar(&monitor(), Mode::Rectangle, false, true, false, true);
        let toolbar = markup_toolbar(
            ToolbarKind::Overlay,
            100,
            Tool::Select,
            &default_style(),
            false,
            false,
            TextTools::Off,
            RecordAction::Available,
        );
        let t = tree(&inputs(Some(&bar), Some(&toolbar), false));
        let top = t.find(Key::Bar(Group::Toolbar)).unwrap();
        assert_eq!(t.elements[top].name, MARKUP_TOOLBAR);
        let rec = t
            .find(Key::Control(Group::Toolbar, ControlId::RecordSelection))
            .expect("Start recording button in UIA tree");
        assert_eq!(t.elements[rec].name, "Start recording");
        assert_eq!(t.elements[rec].role, Role::Button);
        assert_eq!(t.elements[rec].access_key, Some("Alt, V"));
        assert!(t.elements[rec].enabled);
    }

    #[test]
    fn window_mode_reads_the_highlighted_window_by_its_title_and_focuses_it() {
        let w = WindowInfo {
            id: 42,
            bounds: Rect {
                left: 100,
                top: 100,
                right: 900,
                bottom: 700,
            },
            title: "Untitled - Notepad".into(),
        };
        let mut i = inputs(None, None, false);
        i.window = Some(&w);
        let t = tree(&i);
        assert_eq!(names(&t), ["Untitled - Notepad button"]);
        assert_eq!(
            (t.elements[0].role, t.elements[0].rect),
            (Role::Placeholder, w.bounds)
        );
        assert_eq!(t.focus, Some(0));
    }

    #[test]
    fn each_window_holds_the_elements_on_it_and_a_hit_finds_the_control_before_its_bar() {
        let bar = capture_bar(&monitor(), Mode::Rectangle, false, false, false, false);
        let t = tree(&inputs(Some(&bar), None, false));
        let left = monitor().bounds;
        let right = Rect {
            left: 1920,
            right: 3840,
            ..left
        };
        assert_eq!(t.children(None, left), [0]);
        assert!(t.children(None, right).is_empty());
        let close = t.find(Key::Control(Group::Bar, ControlId::Close)).unwrap();
        let at = centre(t.elements[close].rect);
        assert_eq!(t.hit(at, left), Some(close));
        assert_eq!(t.hit(at, right), None);
        let windows = [(1, left), (2, right)];
        assert_eq!(t.window_of(close, &windows), Some(1));
    }

    #[test]
    fn runtime_ids_stay_with_their_element_and_differ_between_bars() {
        let a = Key::Control(Group::Bar, ControlId::Close).uid();
        assert_eq!(a, Key::Control(Group::Bar, ControlId::Close).uid());
        assert_ne!(a, Key::Control(Group::Toolbar, ControlId::Close).uid());
        assert!(a > 0);
    }

    #[test]
    fn the_model_is_kept_only_while_a_client_listens_asked_at_most_once_a_second() {
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let asks = std::cell::Cell::new(0);
        let listening = |answer: bool| {
            asks.set(asks.get() + 1);
            answer
        };
        let mut g = ListenGate::default();
        // A client that asked counts as listening, without a check, for a second.
        g.asked(ms(0));
        assert!(g.keep(ms(999), || listening(false)));
        assert_eq!(asks.get(), 0);
        // Then it is asked again: still listening, trusted for another second.
        assert!(g.keep(ms(1000), || listening(true)));
        assert!(g.keep(ms(1500), || listening(false)));
        assert_eq!(asks.get(), 1);
        // A session's start asks at once.
        g.recheck();
        assert!(!g.keep(ms(1600), || listening(false)));
        // No client any more: every sync asks until one comes back (the roots are gone
        // by then, so no sync runs until the next WM_GETOBJECT).
        assert!(!g.keep(ms(1601), || listening(false)));
        assert_eq!(asks.get(), 3);
    }

    fn size(w: u32, h: u32) -> Option<SelSize> {
        Some(SelSize {
            width: w,
            height: h,
            freeform: false,
        })
    }

    #[test]
    fn a_drag_announces_its_size_at_most_twice_a_second_and_its_last_size_on_release() {
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let mut a = SizeAnnouncer::default();
        // The first change at once, then nothing for 500 ms however often it changes.
        assert_eq!(a.changed(size(10, 10), ms(0)), size(10, 10));
        for (i, n) in (16..500).step_by(16).enumerate() {
            let side = 11 + i as u32;
            assert_eq!(a.changed(size(side, side), ms(n)), None);
        }
        // Past 500 ms the size at that moment.
        assert_eq!(a.changed(size(50, 50), ms(500)), size(50, 50));
        // Held back, then said on release.
        assert_eq!(a.changed(size(60, 40), ms(600)), None);
        assert_eq!(a.settle(ms(610)), size(60, 40));
        // Nothing waits after that, and an unchanged size is never said again.
        assert_eq!(a.settle(ms(620)), None);
        assert_eq!(a.changed(size(60, 40), ms(2000)), None);
        // A new selection starts afresh.
        assert_eq!(a.changed(None, ms(2100)), None);
        assert_eq!(a.changed(size(60, 40), ms(2110)), size(60, 40));
    }

    #[test]
    fn the_size_is_said_in_the_sheets_words() {
        assert_eq!(
            size(640, 480).unwrap().text(),
            "Selection area changed dimensions to 640 by 480 pixels."
        );
        let freeform = SelSize {
            width: 30,
            height: 20,
            freeform: true,
        };
        assert_eq!(
            freeform.text(),
            "Freeform selection area changed dimensions to 30 and 20 pixels."
        );
    }

    #[test]
    fn text_extractor_button_and_submode_back_are_named_for_narrator() {
        let cap = capture_bar(&monitor(), Mode::Rectangle, true, true, false, true);
        let t = tree(&inputs(Some(&cap), None, false));
        let btn = get(&t, "Text extractor");
        assert_eq!(btn.role, Role::Button);
        assert_eq!(btn.access_key, Some("Alt, T, E"));

        let ext = snip_render::extractor_bar(&monitor(), false, true, false, true);
        let t = tree(&inputs(Some(&ext), None, false));
        assert_eq!(t.elements[0].name, OVERLAY_TOOLBAR);
        let back = get(&t, "Back to main screen capture controls");
        assert_eq!(back.role, Role::Button);
    }

    #[test]
    fn instant_record_badge_is_excluded_from_uia_tree() {
        let bar = capture_bar(&monitor(), Mode::Rectangle, false, false, true, false);
        assert!(
            bar.controls
                .iter()
                .any(|c| c.id == ControlId::InstantRecordBadge),
            "test expects instant-record bar to contain the badge"
        );
        let t = tree(&inputs(Some(&bar), None, true));
        assert!(
            t.find(Key::Control(Group::Bar, ControlId::InstantRecordBadge))
                .is_none(),
            "non-interactive InstantRecordBadge must not be exposed as a UIA button"
        );
    }
}
