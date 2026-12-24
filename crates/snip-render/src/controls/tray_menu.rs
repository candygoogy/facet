//! snip's own menu for the notification-area icon: the overlay's menu look in a window of its
//! own, its numbers shared with the windows' menus ([`snip_geometry::design::menu`]). A
//! header with the app's icon, its name over the switch's state ("Shortcuts on" or
//! "Shortcuts are paused") and the shortcuts' switch, then New screenshot, New recording (only
//! once recording exists), Text extractor (only with text recognition on) and Pin from
//! clipboard (only while Pin to screen is on and the clipboard holds a picture), each with its
//! keys as small flat keycaps, dimmed while paused; then Open Facet, Settings and Quit.
//!
//! The same menu, opened on a pinned picture (Pin to screen), is the pin menu
//! ([`TrayMenuContent::pin_opacity`]): Copy, Save as, Open in editor; Zoom 100%, an
//! Opacity slider row and Click-through; Close, Hide all pins, Close all pins and (while a
//! closed pin can come back) Restore closed pin, each with its keys as keycaps. While pins
//! exist the tray menu also offers "Hide pins" (or, while they are hidden, "Show pins (N)")
//! and "Close all pins (N)", while some let the mouse through "Turn off click-through (N)",
//! and while a closed pin can come back "Restore closed pin".
//!
//! Layout and input handling are pure and in the window's own pixels (its top-left is
//! 0, 0); [`place_tray_menu`] says where the window goes. Painting takes a [`Painter`] on
//! the window's swap chain, over Windows' material ([`Surface`]).

use snip_geometry::design::{keycap, menu};
use snip_geometry::{Point, Rect, RectF, Size, dip_to_px};

use std::borrow::Cow;

use super::ControlState;
use super::flyout::{slider_parts, thumb_centre_px};
use super::looks::thumb_centre_dip;
use super::paint::{
    SWITCH_TRACK_DIP, SwitchLook, acrylic_layers, fade, glyph, mix as mix_premultiplied,
    paint_keycaps, paint_slider, paint_switch, theme,
};
use super::slider::Slider;
use crate::controls::preview::Surface;
use crate::painter::{ICON_FONT, Painter, TextAlign, TextStyle, UI_FONT};
use crate::renderer::Image;

/// A row of the tray menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrayItem {
    /// The header's switch: the shortcuts are on (not paused).
    Shortcuts,
    /// "New screenshot", as the screenshot key.
    NewScreenshot,
    /// "New recording", once recording is available.
    NewRecording,
    /// "Text extractor", with text recognition on.
    TextExtractor,
    /// "Pin from clipboard", while Pin to screen is on and the clipboard holds a picture.
    PinClipboard,
    /// "Open Facet": the Home window.
    OpenFacet,
    /// "Settings".
    Settings,
    /// "Quit Facet".
    Quit,
    /// "Close all pins (N)", while pictures are pinned to the screen.
    ClosePins,
    /// The pin menu's "Copy" (Ctrl+C).
    PinCopy,
    /// The pin menu's "Save as" (Ctrl+S).
    PinSaveAs,
    /// The pin menu's "Open in editor".
    PinEdit,
    /// The pin menu's "Zoom 100%" (Ctrl+0).
    PinZoom100,
    /// The pin menu's opacity slider row, 20 % to 100 % in steps of 10.
    PinOpacity,
    /// The pin menu's "Close" (Esc).
    PinClose,
    /// The pin menu's "Close all pins".
    PinCloseAll,
    /// The pin menu's "Click-through": the pin lets the mouse through.
    PinClickThrough,
    /// "Restore closed pin", in the pin menu and the tray menu, while a closed pin can come
    /// back.
    RestorePin,
    /// "Turn off click-through (N)", while pins let the mouse through: they take it again.
    EndClickThrough,
    /// "Hide pins", while pins show: they fade out until shown again.
    HidePins,
    /// "Show pins (N)", while pins are hidden: they come back where they were.
    ShowPins,
    /// The pin menu's "Hide all pins".
    PinHideAll,
}

impl TrayItem {
    /// What the row says, and what Narrator reads for it.
    pub fn label(self) -> &'static str {
        match self {
            TrayItem::Shortcuts => "Shortcuts",
            TrayItem::NewScreenshot => "New screenshot",
            TrayItem::NewRecording => "New recording",
            TrayItem::TextExtractor => "Text extractor",
            TrayItem::PinClipboard => "Pin from clipboard",
            TrayItem::OpenFacet => "Open Facet",
            TrayItem::Settings => "Settings",
            TrayItem::Quit => "Quit Facet",
            TrayItem::ClosePins | TrayItem::PinCloseAll => "Close all pins",
            TrayItem::PinCopy => "Copy",
            TrayItem::PinSaveAs => "Save as",
            TrayItem::PinEdit => "Open in editor",
            TrayItem::PinZoom100 => "Zoom 100%",
            TrayItem::PinOpacity => "Opacity",
            TrayItem::PinClose => "Close",
            TrayItem::PinClickThrough => "Click-through",
            TrayItem::RestorePin => "Restore closed pin",
            TrayItem::EndClickThrough => "Turn off click-through",
            TrayItem::HidePins => "Hide pins",
            TrayItem::ShowPins => "Show pins",
            TrayItem::PinHideAll => "Hide all pins",
        }
    }

    /// Its Segoe Fluent Icons glyph (the header has the app's icon instead).
    fn glyph(self) -> char {
        match self {
            TrayItem::Shortcuts => ' ',
            // Camera, as the capture bar's Snip button.
            TrayItem::NewScreenshot => '\u{E722}',
            // Video.
            TrayItem::NewRecording => '\u{E714}',
            // Font, as the QR chip's text.
            TrayItem::TextExtractor => '\u{E8D2}',
            // Pin: what it makes.
            TrayItem::PinClipboard => '\u{E718}',
            // Home.
            TrayItem::OpenFacet => '\u{E80F}',
            TrayItem::Settings => '\u{E713}',
            // Power button.
            TrayItem::Quit => '\u{E7E8}',
            // Unpin.
            TrayItem::ClosePins | TrayItem::PinCloseAll => '\u{E77A}',
            // The editor's glyphs for the same commands.
            TrayItem::PinCopy => '\u{E8C8}',
            TrayItem::PinSaveAs => '\u{E792}',
            TrayItem::PinEdit => '\u{E70F}',
            TrayItem::PinZoom100 => '\u{E71E}',
            // A half-filled sun: how much shows.
            TrayItem::PinOpacity => '\u{E793}',
            TrayItem::PinClose => '\u{E711}',
            // TouchPointer, as the badge of a click-through pin.
            TrayItem::PinClickThrough | TrayItem::EndClickThrough => '\u{E7C9}',
            // Undo: the close undone.
            TrayItem::RestorePin => '\u{E7A7}',
            // Hide (an eye struck through) and View (an eye).
            TrayItem::HidePins | TrayItem::PinHideAll => '\u{ED1A}',
            TrayItem::ShowPins => '\u{E890}',
        }
    }
}

/// What the menu shows: the pause state, which items there are, and each one's keys (one
/// keycap per part, `Win`, `Shift`, `S`; none when the key is not snip's).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TrayMenuContent {
    /// The shortcuts are paused: the switch is off, the keycaps greyed.
    pub paused: bool,
    /// "New recording" is offered.
    pub recording: bool,
    /// "Text extractor" is offered.
    pub text_extractor: bool,
    /// The screenshot key's parts.
    pub screenshot_keys: Vec<String>,
    /// The record key's parts.
    pub record_keys: Vec<String>,
    /// The Text extractor's key's parts.
    pub text_keys: Vec<String>,
    /// "Pin from clipboard" is offered: Pin to screen is on and the clipboard holds a
    /// picture.
    pub pin_clipboard: bool,
    /// Its key's parts.
    pub pin_clipboard_keys: Vec<String>,
    /// How many pictures are pinned: the tray menu offers "Close all pins (N)" while there
    /// are any.
    pub pins: usize,
    /// `Some`: this is the pin menu, of a pin at this opacity (percent), not the tray
    /// menu.
    pub pin_opacity: Option<u8>,
    /// How many pins let the mouse through: the tray menu offers "Turn off click-through
    /// (N)" while there are any.
    pub click_through: usize,
    /// A closed pin can come back: both menus offer "Restore closed pin".
    pub restore: bool,
    /// How many pins are hidden: the tray menu offers "Show pins (N)" instead of "Hide
    /// pins" while there are any.
    pub hidden_pins: usize,
}

/// A key the menu handles while it has the keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayKey {
    /// The row above, wrapping.
    Up,
    /// The row below, wrapping.
    Down,
    /// The first row (the switch).
    Home,
    /// The last row (Quit).
    End,
    /// Picks the highlighted row.
    Enter,
    /// As Enter.
    Space,
    /// Closes the menu.
    Escape,
    /// On the opacity row: one step less.
    Left,
    /// On the opacity row: one step more.
    Right,
}

/// What the menu did with a key or a click.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayResponse {
    /// Nothing changed.
    None,
    /// Its look changed: paint it again.
    Changed,
    /// A row was picked. The switch has already turned over ([`TrayMenuContent::paused`]),
    /// and the menu stays open for it, as for the opacity row, whose new value is in
    /// [`TrayMenuContent::pin_opacity`]; any other row closes the menu.
    Picked(TrayItem),
    /// Esc: close the menu.
    Close,
}

/// The laid-out menu, in the window's pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct TrayMenu {
    /// What it shows.
    pub content: TrayMenuContent,
    /// The scale it was laid out at, in percent.
    pub scale_percent: u32,
    /// The window's size.
    pub size: Size,
    /// The rows, top to bottom: the header first, then the items.
    pub rows: Vec<(TrayItem, Rect)>,
    /// The dividers, each a full-width line.
    pub dividers: Vec<Rect>,
    /// The row under the pointer or chosen with the arrow keys.
    pub highlight: Option<TrayItem>,
    /// The row the main button went down on, while it is held.
    pub pressed: Option<TrayItem>,
    /// The pin menu's opacity slider, in tens of percent (2 to 10).
    pub opacity: Option<Slider>,
    /// The opacity slider's thumb is held.
    pub dragging: bool,
}

// Sizes in DIPs: the menu family's ([`menu`]): 292 wide, 4 of padding, a 52-DIP header with
// a 32-DIP icon 12 in, items 36 high and 2 apart with corners of 4, the icon from 12 to 28
// and the label from 40; small keycaps ([`keycap::SMALL`]).
const WIDTH: f32 = menu::COMMAND_WIDTH;
const PAD: f32 = menu::PAD;
const HEADER: f32 = menu::HEADER;
const HEADER_INSET: f32 = menu::RIGHT;
const APP_ICON: f32 = menu::HEADER_ICON;
const NAME_GAP: f32 = 12.0;
const DIVIDER_GAP: f32 = menu::SEPARATOR_GAP;
const ITEM: f32 = menu::ROW;
const ITEM_GAP: f32 = menu::ROW_GAP;
const ROW_RADIUS: f32 = menu::ROW_RADIUS;
const RADIUS: f32 = menu::RADIUS;
const ITEM_ICON: (f32, f32) = menu::ICON;
const ITEM_LABEL: f32 = menu::LABEL;
/// The right inset of the keycaps and the opacity row's value.
const CAPS_INSET: f32 = menu::RIGHT;
/// The switch, as the overlay's switch rows have it ([`paint_switch`]).
const SWITCH: (f32, f32) = SWITCH_TRACK_DIP;
/// The pin menu's opacity row: the slider's width, the value's width at its right and the
/// space between them, the thumb, the track.
const OPACITY_SLIDER: f32 = 96.0;
const OPACITY_VALUE: f32 = 36.0;
const OPACITY_GAP: f32 = 8.0;
const OPACITY_THUMB: f32 = 20.0;
const OPACITY_TRACK: f32 = 4.0;
/// Space between the icon and the menu, in DIPs.
pub const TRAY_MENU_GAP_DIP: f32 = 8.0;
/// The menu's name, the app's.
pub const TRAY_MENU_TITLE: &str = "Facet";

/// The header's second line: what the switch says now.
pub fn tray_status_line(paused: bool) -> &'static str {
    if paused {
        "Shortcuts are paused"
    } else {
        "Shortcuts are on"
    }
}

/// Lays out the menu of `content` at `scale_percent`.
pub fn tray_menu(content: TrayMenuContent, scale_percent: u32) -> TrayMenu {
    if content.pin_opacity.is_some() {
        return pin_menu(content, scale_percent);
    }
    let px = |dip: f32| dip_to_px(dip, scale_percent);
    let width = px(WIDTH);
    let (left, right) = (px(PAD), width - px(PAD));
    let mut rows = Vec::new();
    let mut dividers = Vec::new();
    let mut y = px(PAD);
    let row = |top: i32, h: i32| Rect {
        left,
        top,
        right,
        bottom: top + h,
    };
    rows.push((TrayItem::Shortcuts, row(y, px(HEADER))));
    y += px(HEADER);
    let mut divider = |y: &mut i32| {
        *y += px(DIVIDER_GAP);
        let line = px(1.0).max(1);
        dividers.push(Rect {
            left: 0,
            top: *y,
            right: width,
            bottom: *y + line,
        });
        *y += line + px(DIVIDER_GAP);
    };
    divider(&mut y);
    let mut first = vec![TrayItem::NewScreenshot];
    if content.recording {
        first.push(TrayItem::NewRecording);
    }
    if content.text_extractor {
        first.push(TrayItem::TextExtractor);
    }
    if content.pin_clipboard {
        first.push(TrayItem::PinClipboard);
    }
    let last = vec![TrayItem::OpenFacet, TrayItem::Settings, TrayItem::Quit];
    let mut groups = vec![first];
    let mut pins = Vec::new();
    if content.hidden_pins > 0 {
        pins.push(TrayItem::ShowPins);
    } else if content.pins > 0 {
        pins.push(TrayItem::HidePins);
    }
    if content.pins > 0 {
        pins.push(TrayItem::ClosePins);
    }
    if content.click_through > 0 {
        pins.push(TrayItem::EndClickThrough);
    }
    if content.restore {
        pins.push(TrayItem::RestorePin);
    }
    if !pins.is_empty() {
        groups.push(pins);
    }
    groups.push(last);
    for (group, items) in groups.into_iter().enumerate() {
        if group > 0 {
            y -= px(ITEM_GAP);
            divider(&mut y);
        }
        for item in items {
            rows.push((item, row(y, px(ITEM))));
            y += px(ITEM) + px(ITEM_GAP);
        }
    }
    y += px(PAD) - px(ITEM_GAP);
    TrayMenu {
        content,
        scale_percent,
        size: Size {
            w: u32::try_from(width).unwrap_or(1),
            h: u32::try_from(y).unwrap_or(1),
        },
        rows,
        dividers,
        highlight: None,
        pressed: None,
        opacity: None,
        dragging: false,
    }
}

/// The pin menu of `content` (its [`TrayMenuContent::pin_opacity`] set) at
/// `scale_percent`: the "…" menu's width, three groups of rows, no header.
fn pin_menu(content: TrayMenuContent, scale_percent: u32) -> TrayMenu {
    use TrayItem::*;
    let px = |dip: f32| dip_to_px(dip, scale_percent);
    let width = px(menu::MORE_WIDTH);
    let (left, right) = (px(PAD), width - px(PAD));
    let mut rows = Vec::new();
    let mut dividers = Vec::new();
    let mut y = px(PAD);
    let mut last = vec![PinClose, PinHideAll, PinCloseAll];
    if content.restore {
        last.push(RestorePin);
    }
    let groups = [
        vec![PinCopy, PinSaveAs, PinEdit],
        vec![PinZoom100, PinOpacity, PinClickThrough],
        last,
    ];
    for (group, items) in groups.into_iter().enumerate() {
        if group > 0 {
            y += px(DIVIDER_GAP) - px(ITEM_GAP);
            let line = px(1.0).max(1);
            dividers.push(Rect {
                left: 0,
                top: y,
                right: width,
                bottom: y + line,
            });
            y += line + px(DIVIDER_GAP);
        }
        for item in items {
            rows.push((
                item,
                Rect {
                    left,
                    top: y,
                    right,
                    bottom: y + px(ITEM),
                },
            ));
            y += px(ITEM) + px(ITEM_GAP);
        }
    }
    y += px(PAD) - px(ITEM_GAP);
    let opacity = rows.iter().find(|r| r.0 == PinOpacity).map(|&(_, r)| {
        let value_left = r.right - px(CAPS_INSET) - px(OPACITY_VALUE);
        let thumb = px(OPACITY_THUMB);
        let slider_right = value_left - px(OPACITY_GAP) - thumb / 2;
        let slider_left = value_left - px(OPACITY_GAP) - px(OPACITY_SLIDER) + thumb / 2;
        let cy = (r.top + r.bottom) / 2;
        let track = Rect {
            left: slider_left,
            top: cy - px(OPACITY_TRACK) / 2,
            right: slider_right,
            bottom: cy - px(OPACITY_TRACK) / 2 + px(OPACITY_TRACK),
        };
        let tens = f32::from(content.pin_opacity.unwrap_or(100)) / 10.0;
        Slider::new(track, thumb, 2.0, 10.0, tens)
    });
    TrayMenu {
        content,
        scale_percent,
        size: Size {
            w: u32::try_from(width).unwrap_or(1),
            h: u32::try_from(y).unwrap_or(1),
        },
        rows,
        dividers,
        highlight: None,
        pressed: None,
        opacity,
        dragging: false,
    }
}

impl TrayMenu {
    /// What row `item` says, and what Narrator reads for it: "Close all pins (3)" in the
    /// tray menu.
    pub fn label(&self, item: TrayItem) -> Cow<'static, str> {
        match item {
            TrayItem::ClosePins => Cow::Owned(format!("Close all pins ({})", self.content.pins)),
            TrayItem::EndClickThrough => Cow::Owned(format!(
                "Turn off click-through ({})",
                self.content.click_through
            )),
            TrayItem::ShowPins => Cow::Owned(format!("Show pins ({})", self.content.hidden_pins)),
            _ => Cow::Borrowed(item.label()),
        }
    }

    /// The pin menu's opacity now, in percent.
    pub fn pin_opacity(&self) -> Option<u8> {
        self.content.pin_opacity
    }

    /// Where the opacity slider takes the pointer: its track and the thumb's reach either
    /// side, the thumb's height across.
    fn on_slider(&self, p: Point) -> bool {
        self.opacity.is_some_and(|s| {
            let half = (s.thumb.right - s.thumb.left) / 2;
            Rect {
                left: s.track.left - half,
                top: s.thumb.top,
                right: s.track.right + half,
                bottom: s.thumb.bottom,
            }
            .contains(p)
        })
    }

    /// The opacity slider to `tens` (2 to 10): `Picked(PinOpacity)` when it changed.
    fn set_opacity(&mut self, tens: f32) -> TrayResponse {
        let Some(s) = self.opacity.as_mut() else {
            return TrayResponse::None;
        };
        let before = s.value;
        s.set_value(tens);
        if s.value == before {
            return TrayResponse::None;
        }
        self.content.pin_opacity = Some((s.value * 10.0).round() as u8);
        TrayResponse::Picked(TrayItem::PinOpacity)
    }

    /// The pointer moved to `p` with the main button held on the opacity slider: the
    /// thumb follows it.
    pub fn drag(&mut self, p: Point) -> TrayResponse {
        match self.opacity {
            Some(s) if self.dragging => self.set_opacity(s.value_at(p.x)),
            _ => TrayResponse::None,
        }
    }
    /// How row `item` looks now: pressed, lit (under the pointer or chosen with the
    /// arrow keys) or at rest.
    pub fn row_state(&self, item: TrayItem) -> ControlState {
        if self.pressed == Some(item) {
            ControlState::Pressed
        } else if self.highlight == Some(item) {
            ControlState::Hovered
        } else {
            ControlState::Normal
        }
    }

    /// The row under `p`.
    pub fn hit(&self, p: Point) -> Option<TrayItem> {
        self.rows
            .iter()
            .find(|(_, r)| r.contains(p))
            .map(|(item, _)| *item)
    }

    /// The rect of `item`'s row, if it has one.
    pub fn row(&self, item: TrayItem) -> Option<Rect> {
        self.rows.iter().find(|(i, _)| *i == item).map(|(_, r)| *r)
    }

    /// The pointer moved to `p` (`None`: it left the window): the row under it lights up.
    /// Returns whether anything changed.
    pub fn hover(&mut self, p: Option<Point>) -> bool {
        let hit = p.and_then(|p| self.hit(p));
        if self.highlight == hit {
            return false;
        }
        self.highlight = hit;
        true
    }

    /// The main button went down at `p`.
    pub fn press(&mut self, p: Point) -> TrayResponse {
        let hit = self.hit(p);
        self.highlight = hit;
        if hit == Some(TrayItem::PinOpacity) {
            // The slider row is never pressed as a whole: its thumb is taken.
            if !self.on_slider(p) {
                return TrayResponse::Changed;
            }
            self.dragging = true;
            return match self.drag(p) {
                TrayResponse::None => TrayResponse::Changed,
                r => r,
            };
        }
        if self.pressed == hit {
            return TrayResponse::None;
        }
        self.pressed = hit;
        TrayResponse::Changed
    }

    /// The main button came up at `p`: picks the row it went down on, if it is still under
    /// the pointer.
    pub fn release(&mut self, p: Point) -> TrayResponse {
        if std::mem::take(&mut self.dragging) {
            return TrayResponse::Changed;
        }
        let Some(pressed) = self.pressed.take() else {
            return TrayResponse::None;
        };
        if self.hit(p) == Some(pressed) {
            self.pick(pressed)
        } else {
            TrayResponse::Changed
        }
    }

    /// A key.
    pub fn key(&mut self, key: TrayKey) -> TrayResponse {
        let n = self.rows.len();
        if n == 0 {
            return TrayResponse::None;
        }
        let at = self
            .highlight
            .and_then(|h| self.rows.iter().position(|(i, _)| *i == h));
        let to = match key {
            TrayKey::Escape => return TrayResponse::Close,
            TrayKey::Left | TrayKey::Right => {
                return match (self.highlight, self.opacity) {
                    (Some(TrayItem::PinOpacity), Some(s)) => {
                        self.set_opacity(s.step(if key == TrayKey::Left { -1 } else { 1 }))
                    }
                    _ => TrayResponse::None,
                };
            }
            TrayKey::Enter | TrayKey::Space => {
                return match self.highlight {
                    // The slider row has nothing to pick: its arrows set it.
                    Some(TrayItem::PinOpacity) => TrayResponse::None,
                    Some(item) => self.pick(item),
                    None => TrayResponse::None,
                };
            }
            TrayKey::Home => 0,
            TrayKey::End => n - 1,
            // Nothing lit yet: Down starts at the first item, past the header's switch
            // (the pin menu has none).
            TrayKey::Down => {
                let first = usize::from(self.rows[0].0 == TrayItem::Shortcuts);
                at.map_or(first.min(n - 1), |i| (i + 1) % n)
            }
            TrayKey::Up => at.map_or(n - 1, |i| (i + n - 1) % n),
        };
        let item = self.rows[to].0;
        if self.highlight == Some(item) {
            return TrayResponse::None;
        }
        self.highlight = Some(item);
        TrayResponse::Changed
    }

    /// Picks `item`: the switch turns over and the menu stays; the others close it.
    fn pick(&mut self, item: TrayItem) -> TrayResponse {
        if item == TrayItem::Shortcuts {
            self.content.paused = !self.content.paused;
        }
        TrayResponse::Picked(item)
    }

    /// The keys shown for `item`, one keycap each.
    pub fn keys(&self, item: TrayItem) -> Vec<String> {
        let fixed = |keys: &[&str]| keys.iter().map(|k| (*k).to_string()).collect();
        match item {
            TrayItem::NewScreenshot => self.content.screenshot_keys.clone(),
            TrayItem::NewRecording => self.content.record_keys.clone(),
            TrayItem::TextExtractor => self.content.text_keys.clone(),
            TrayItem::PinClipboard => self.content.pin_clipboard_keys.clone(),
            TrayItem::PinCopy => fixed(&["Ctrl", "C"]),
            TrayItem::PinSaveAs => fixed(&["Ctrl", "S"]),
            TrayItem::PinZoom100 => fixed(&["Ctrl", "0"]),
            TrayItem::PinClose => fixed(&["Esc"]),
            _ => Vec::new(),
        }
    }
}

/// Where the menu of `size` goes for a click at `at` on the icon at `icon` (its rect in
/// the notification area, when the shell gives it), on the monitor with work area `work`
/// at `scale_percent`, and whether it opens above the icon. As Windows' own menus there:
/// above the icon, clear of it, starting at the click and running right, flipped below
/// the icon when there is no room above (a taskbar at the top) and to the left of the
/// click when there is none to the right; always kept inside the work area.
pub fn place_tray_menu(
    at: Point,
    icon: Option<Rect>,
    size: Size,
    work: Rect,
    scale_percent: u32,
) -> (Rect, bool) {
    let (w, h) = (size.w as i32, size.h as i32);
    let gap = dip_to_px(TRAY_MENU_GAP_DIP, scale_percent);
    let icon = icon.unwrap_or(Rect {
        left: at.x,
        top: at.y,
        right: at.x + 1,
        bottom: at.y + 1,
    });
    let keep = |v: i32, lo: i32, hi: i32| v.min(hi).max(lo);
    let left = if at.x + w <= work.right {
        at.x
    } else {
        at.x - w
    };
    let left = keep(left, work.left, work.right - w);
    let above_top = icon.top - gap - h;
    let below_top = icon.bottom + gap;
    let (top, above) = if above_top >= work.top {
        (above_top, true)
    } else if below_top + h <= work.bottom {
        (below_top, false)
    } else {
        // Room on neither side (a side taskbar's icon low on the screen): as low as fits.
        (keep(above_top, work.top, work.bottom - h), true)
    };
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

/// What [`paint_tray_menu`] paints besides the menu itself.
pub struct TrayMenuView<'a> {
    /// The menu.
    pub menu: &'a TrayMenu,
    /// Windows' dark mode.
    pub dark: bool,
    /// The accent for the switch's track (AccentFillColorDefault).
    pub accent: [u8; 4],
    /// What is under the content.
    pub surface: Surface,
    /// The app's icon at 32 DIPs, if there is one (paler while paused, made so by the
    /// caller); a plain tile stands in without.
    pub icon: Option<&'a Image>,
    /// Where the switch's knob is, 0.0 off to 1.0 on: it slides when the switch turns (and
    /// the keycaps brighten or dim with it).
    pub switch: f32,
    /// The header's second line, 0.0 "Shortcuts are paused" to 1.0 "Shortcuts are on": they
    /// cross-fade when the switch turns.
    pub line: f32,
    /// How the switch looks while it moves ([`crate::SwitchMotion`]); `None`: from
    /// [`TrayMenuView::switch`] and the header's look.
    pub knob: Option<SwitchLook>,
    /// The pin menu's opacity slider's thumb, its accent centre's radius in DIPs while it
    /// grows or shrinks; `None`: the size of its state ([`pin_opacity_thumb_state`]).
    pub thumb: Option<f32>,
    /// The rows still blending out of an old look ([`TrayMenu::row_state`],
    /// [`crate::row_pace`]): each with the look it blends from and how far, 0.0 to 1.0. A
    /// row lights at once and fades out.
    pub fades: &'a [(TrayItem, ControlState, f32)],
}

/// Paints the menu of `view` with its top-left at the painter's origin: its surface
/// (acrylic layers over Windows' material for [`Surface::System`], all of it for
/// [`Surface::Solid`]), the header and the rows. The window fades and moves it as a whole.
pub fn paint_tray_menu(p: &mut Painter<'_>, view: &TrayMenuView<'_>) {
    let m = view.menu;
    let t = theme(view.dark);
    let scale = m.scale_percent;
    let px = |dip: f32| dip_to_px(dip, scale) as f32;
    let whole = RectF {
        left: 0.0,
        top: 0.0,
        right: m.size.w as f32,
        bottom: m.size.h as f32,
    };
    let radius = px(RADIUS);
    let contrast = super::paint::contrast_surface(p, whole, radius, scale);
    match view.surface {
        _ if contrast => {}
        Surface::System => acrylic_layers(p, whole, radius, view.dark),
        Surface::SystemFlat => {}
        Surface::Solid => {
            p.fill_round_rect(whole, radius, t.solid);
            let w = px(1.0).max(1.0);
            p.stroke_round_rect(whole.grow(-w / 2.0), radius - w / 2.0, w, t.stroke);
        }
    }
    for d in &m.dividers {
        p.fill_rect(RectF::from(*d), t.divider);
    }
    let text = |size: f32, weight: u16, align| TextStyle {
        family: UI_FONT,
        size: px(size),
        weight,
        align,
    };
    for &(item, rect) in &m.rows {
        let r = RectF::from(rect);
        let now = m.row_state(item);
        let (from, k) = view
            .fades
            .iter()
            .find(|f| f.0 == item)
            .map_or((now, 1.0), |f| (f.1, f.2));
        // The share of the blend in a look `of` picks, 0.0 to 1.0.
        let weight = |of: fn(ControlState) -> bool| {
            let w = |s: ControlState| if of(s) { 1.0 } else { 0.0 };
            w(from) + (w(now) - w(from)) * k
        };
        let fill_for = |s: ControlState| match s {
            ControlState::Pressed => t.pressed,
            ControlState::Hovered => t.hover,
            _ => [0, 0, 0, 0],
        };
        let fill = mix_premultiplied(fill_for(from), fill_for(now), k);
        if fill[3] > 0 {
            p.fill_round_rect(r, px(ROW_RADIUS), fill);
        }
        // The lit row: the hover fill with a hairline inside it, crisp at every
        // scale.
        let hairline = weight(|s| s == ControlState::Hovered);
        if hairline > 0.0 {
            let w = px(1.0).max(1.0);
            let line = fade(t.divider, hairline);
            p.stroke_round_rect(r.grow(-w / 2.0), px(ROW_RADIUS) - w / 2.0, w, line);
        }
        // WinUI: a pressed item's text is the secondary colour.
        let ink = mix(
            t.icon,
            t.icon_secondary,
            weight(|s| s == ControlState::Pressed),
        );
        // In a contrast theme, HighlightText as the Highlight fill comes in.
        let ink = match t.contrast {
            Some(c) => mix(
                ink,
                c.highlight_text,
                weight(|s| matches!(s, ControlState::Hovered | ControlState::Pressed)),
            ),
            None => ink,
        };
        if item == TrayItem::Shortcuts {
            let lit = weight(|s| matches!(s, ControlState::Hovered | ControlState::Pressed));
            let pressed = weight(|s| s == ControlState::Pressed);
            paint_header(p, view, r, ink, (lit, pressed));
            continue;
        }
        let icon = TextStyle {
            family: ICON_FONT,
            size: px(16.0),
            weight: 400,
            align: TextAlign::Center,
        };
        let icon_r = RectF {
            left: r.left + px(ITEM_ICON.0),
            right: r.left + px(ITEM_ICON.1),
            ..r
        };
        glyph(p, item.glyph(), icon_r, &icon, ink);
        let label = RectF {
            left: r.left + px(ITEM_LABEL),
            ..r
        };
        p.text(
            &m.label(item),
            label,
            &text(14.0, 400, TextAlign::Start),
            ink,
        );
        if item == TrayItem::PinOpacity {
            paint_opacity(p, view, r, ink);
            continue;
        }
        let keys = m.keys(item);
        if !keys.is_empty() {
            let paint = |p: &mut Painter<'_>| paint_keycaps(p, &keys, r, view.dark, scale);
            // Dimmed while paused, brightening and dimming with the switch's knob.
            let strength = keycap::PAUSED + (1.0 - keycap::PAUSED) * view.switch.clamp(0.0, 1.0);
            if strength < 1.0 {
                p.opacity_within(r, strength, paint);
            } else {
                paint(p);
            }
        }
    }
}

/// The header in `r`: the app's icon, the name, the switch at the right.
/// `lit` is how far the row is lit and how far it is pressed, each 0.0 to 1.0: the knob
/// grows with the first and stretches with the second.
fn paint_header(
    p: &mut Painter<'_>,
    view: &TrayMenuView<'_>,
    r: RectF,
    ink: [u8; 4],
    (lit, pressed): (f32, f32),
) {
    let t = theme(view.dark);
    let scale = view.menu.scale_percent;
    let px = |dip: f32| dip_to_px(dip, scale) as f32;
    let size = px(APP_ICON);
    let top = ((r.top + r.bottom - size) / 2.0).round();
    let icon = RectF {
        left: r.left + px(HEADER_INSET),
        top,
        right: r.left + px(HEADER_INSET) + size,
        bottom: top + size,
    };
    match view.icon {
        Some(image) => {
            let src = Rect {
                left: 0,
                top: 0,
                right: image.size().w as i32,
                bottom: image.size().h as i32,
            };
            p.bitmap(image, src, icon);
        }
        None => p.fill_round_rect(icon, px(8.0), view.accent),
    }
    let name = RectF {
        left: icon.right + px(NAME_GAP),
        right: r.right - px(HEADER_INSET + SWITCH.0 + 8.0),
        ..r
    };
    // The name (14/20 semibold) over the switch's state (12/16 secondary), centred together.
    let mid = ((r.top + r.bottom) / 2.0).round();
    let title = RectF {
        top: mid - px(18.0),
        bottom: mid + px(2.0),
        ..name
    };
    let style = TextStyle {
        family: UI_FONT,
        size: px(14.0),
        weight: 600,
        align: TextAlign::Start,
    };
    p.text(TRAY_MENU_TITLE, title, &style, ink);
    let status = RectF {
        top: mid + px(2.0),
        bottom: mid + px(18.0),
        ..name
    };
    let small = TextStyle {
        size: px(12.0),
        weight: 400,
        ..style
    };
    let on = view.line.clamp(0.0, 1.0);
    for (paused, alpha) in [(false, on), (true, 1.0 - on)] {
        if alpha > 0.0 {
            p.text(
                tray_status_line(paused),
                status,
                &small,
                fade(
                    if t.contrast.is_some() {
                        ink
                    } else {
                        t.icon_secondary
                    },
                    alpha,
                ),
            );
        }
    }

    let (tw, th) = (px(SWITCH.0), px(SWITCH.1));
    let top = ((r.top + r.bottom) / 2.0 - th / 2.0).round();
    let track = RectF {
        left: r.right - px(HEADER_INSET) - tw,
        top,
        right: r.right - px(HEADER_INSET),
        bottom: top + th,
    };
    let look = view.knob.unwrap_or(SwitchLook {
        on: view.switch,
        fill: view.switch,
        hover: lit,
        press: pressed,
    });
    paint_switch(p, track, look, view.accent, view.dark, scale);
}

/// The look of the pin menu's opacity slider's thumb: pressed while dragged, hovered while
/// its row is lit. Its accent centre grows and shrinks over [`crate::BUTTON_BLEND`] as
/// every slider's ([`TrayMenuView::thumb`]).
pub fn pin_opacity_thumb_state(m: &TrayMenu) -> ControlState {
    if m.dragging {
        ControlState::Pressed
    } else if m.highlight == Some(TrayItem::PinOpacity) {
        ControlState::Hovered
    } else {
        ControlState::Normal
    }
}

/// The pin menu's opacity row `r` past its label: the slider (the flyouts' look) and the
/// value at the right, in `ink`.
fn paint_opacity(p: &mut Painter<'_>, view: &TrayMenuView<'_>, r: RectF, ink: [u8; 4]) {
    let m = view.menu;
    let Some(s) = m.opacity else { return };
    let scale = m.scale_percent;
    let px = |dip: f32| dip_to_px(dip, scale) as f32;
    let radius = view
        .thumb
        .unwrap_or_else(|| thumb_centre_dip(pin_opacity_thumb_state(m)));
    let parts = slider_parts(&s, thumb_centre_px(radius, scale));
    paint_slider(p, &parts, view.accent, view.dark, scale);
    let value = RectF {
        left: r.right - px(CAPS_INSET) - px(OPACITY_VALUE),
        right: r.right - px(CAPS_INSET),
        ..r
    };
    let style = TextStyle {
        family: UI_FONT,
        size: px(12.0),
        weight: 400,
        align: TextAlign::End,
    };
    let percent = m.content.pin_opacity.unwrap_or(100);
    p.text(&format!("{percent}%"), value, &style, ink);
}

/// `a` to `b` by `t`, each channel.
fn mix(a: [u8; 4], b: [u8; 4], t: f32) -> [u8; 4] {
    let t = t.clamp(0.0, 1.0);
    std::array::from_fn(|i| {
        (f32::from(a[i]) + (f32::from(b[i]) - f32::from(a[i])) * t).round() as u8
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn content(paused: bool) -> TrayMenuContent {
        TrayMenuContent {
            paused,
            recording: false,
            text_extractor: true,
            screenshot_keys: vec!["Win".into(), "Shift".into(), "S".into()],
            record_keys: Vec::new(),
            text_keys: vec!["Win".into(), "Shift".into(), "T".into()],
            pin_clipboard: false,
            pin_clipboard_keys: Vec::new(),
            pins: 0,
            pin_opacity: None,
            click_through: 0,
            restore: false,
            hidden_pins: 0,
        }
    }

    /// The tray menu offers "Close all pins (N)" only while pins exist.
    #[test]
    fn the_tray_menu_offers_to_close_the_pins_while_there_are_any() {
        assert!(!items(&tray_menu(content(false), 100)).contains(&TrayItem::ClosePins));
        let mut c = content(false);
        c.pins = 3;
        let m = tray_menu(c, 100);
        assert!(items(&m).contains(&TrayItem::ClosePins));
        assert_eq!(m.label(TrayItem::ClosePins), "Close all pins (3)");
        // Shown pins can be hidden; hidden ones shown again, counted.
        assert!(items(&m).contains(&TrayItem::HidePins));
        assert!(!items(&m).contains(&TrayItem::ShowPins));
        let mut c = content(false);
        c.pins = 3;
        c.hidden_pins = 3;
        let hidden = tray_menu(c, 100);
        assert!(items(&hidden).contains(&TrayItem::ShowPins));
        assert!(!items(&hidden).contains(&TrayItem::HidePins));
        assert_eq!(hidden.label(TrayItem::ShowPins), "Show pins (3)");
        // Close all still closes them.
        assert!(items(&hidden).contains(&TrayItem::ClosePins));
        assert_eq!(m.dividers.len(), 3);
        // Click-through pins and a closed pin to bring back: in the same group.
        let mut c = content(false);
        c.pins = 2;
        c.click_through = 1;
        c.restore = true;
        let m = tray_menu(c, 100);
        let rows = items(&m);
        let at = rows.iter().position(|&i| i == TrayItem::HidePins).unwrap();
        assert_eq!(
            rows[at..at + 4],
            [
                TrayItem::HidePins,
                TrayItem::ClosePins,
                TrayItem::EndClickThrough,
                TrayItem::RestorePin
            ]
        );
        assert_eq!(
            m.label(TrayItem::EndClickThrough),
            "Turn off click-through (1)"
        );
        assert_eq!(m.dividers.len(), 3);
    }

    /// "Pin from clipboard" comes after the Text extractor, with its keys, only while it is
    /// offered.
    #[test]
    fn the_tray_menu_offers_pin_from_clipboard_only_when_told() {
        assert!(!items(&tray_menu(content(false), 100)).contains(&TrayItem::PinClipboard));
        let mut c = content(false);
        c.pin_clipboard = true;
        c.pin_clipboard_keys = vec!["Ctrl".into(), "Alt".into(), "V".into()];
        let m = tray_menu(c, 100);
        let rows = items(&m);
        let at = rows
            .iter()
            .position(|&i| i == TrayItem::TextExtractor)
            .unwrap();
        assert_eq!(rows[at + 1], TrayItem::PinClipboard);
        assert_eq!(m.keys(TrayItem::PinClipboard), ["Ctrl", "Alt", "V"]);
        assert_eq!(m.label(TrayItem::PinClipboard), "Pin from clipboard");
        // In the first group: no new divider.
        assert_eq!(
            m.dividers.len(),
            tray_menu(content(false), 100).dividers.len()
        );
    }

    /// The pin menu: its rows and keys, and the opacity row's slider set by a drag and by
    /// the arrows, the menu staying open.
    #[test]
    fn the_pin_menu_has_its_rows_and_an_opacity_slider() {
        use TrayItem::*;
        let c = TrayMenuContent {
            pin_opacity: Some(100),
            ..TrayMenuContent::default()
        };
        let mut m = tray_menu(c, 100);
        assert_eq!(
            items(&m),
            [
                PinCopy,
                PinSaveAs,
                PinEdit,
                PinZoom100,
                PinOpacity,
                PinClickThrough,
                PinClose,
                PinHideAll,
                PinCloseAll
            ]
        );
        let with_restore = tray_menu(
            TrayMenuContent {
                pin_opacity: Some(100),
                restore: true,
                ..TrayMenuContent::default()
            },
            100,
        );
        assert_eq!(items(&with_restore).last(), Some(&RestorePin));
        assert_eq!(m.size.w, 240);
        assert_eq!(m.keys(PinCopy), ["Ctrl", "C"]);
        assert_eq!(m.keys(PinClose), ["Esc"]);
        // Down starts at the first row: no header here.
        m.key(TrayKey::Down);
        assert_eq!(m.highlight, Some(PinCopy));
        let s = m.opacity.unwrap();
        let mid_y = (s.track.top + s.track.bottom) / 2;
        // A press at the slider's left end: 20 %, and the thumb follows the drag.
        let at = Point {
            x: s.track.left,
            y: mid_y,
        };
        assert_eq!(m.press(at), TrayResponse::Picked(PinOpacity));
        assert_eq!(m.pin_opacity(), Some(20));
        let mid = Point {
            x: (s.track.left + s.track.right) / 2,
            y: mid_y,
        };
        assert_eq!(m.drag(mid), TrayResponse::Picked(PinOpacity));
        assert_eq!(m.pin_opacity(), Some(60));
        assert_eq!(m.release(mid), TrayResponse::Changed);
        assert_eq!(m.drag(at), TrayResponse::None);
        // The arrows on the lit row, kept in the range.
        assert_eq!(m.key(TrayKey::Right), TrayResponse::Picked(PinOpacity));
        assert_eq!(m.pin_opacity(), Some(70));
        for _ in 0..5 {
            m.key(TrayKey::Right);
        }
        assert_eq!(m.pin_opacity(), Some(100));
        assert_eq!(m.key(TrayKey::Enter), TrayResponse::None);
        m.key(TrayKey::End);
        assert_eq!(m.key(TrayKey::Enter), TrayResponse::Picked(PinCloseAll));
    }

    fn items(m: &TrayMenu) -> Vec<TrayItem> {
        m.rows.iter().map(|r| r.0).collect()
    }

    #[test]
    fn rows_follow_what_is_offered() {
        use TrayItem::*;
        let m = tray_menu(content(false), 100);
        assert_eq!(
            items(&m),
            [
                Shortcuts,
                NewScreenshot,
                TextExtractor,
                OpenFacet,
                Settings,
                Quit
            ]
        );
        assert_eq!(m.dividers.len(), 2);
        // 4 + 52 + (4 + 1 + 4) + 36 + 2 + 36 + (4 + 1 + 4) + 3 x 36 + 2 x 2 + 4.
        assert_eq!((m.size.w, m.size.h), (292, 264));
        let mut c = content(false);
        c.recording = true;
        c.text_extractor = false;
        assert_eq!(
            items(&tray_menu(c, 150)),
            [
                Shortcuts,
                NewScreenshot,
                NewRecording,
                OpenFacet,
                Settings,
                Quit
            ]
        );
    }

    /// T1: the header names what the switch does, in both states.
    #[test]
    fn the_header_says_whether_the_shortcuts_are_on() {
        assert_eq!(tray_status_line(false), "Shortcuts are on");
        assert_eq!(tray_status_line(true), "Shortcuts are paused");
    }

    #[test]
    fn keys_move_over_the_rows_and_wrap() {
        use TrayItem::*;
        let mut m = tray_menu(content(false), 100);
        assert_eq!(m.key(TrayKey::Enter), TrayResponse::None);
        // Down starts at the first item, past the switch.
        assert_eq!(m.key(TrayKey::Down), TrayResponse::Changed);
        assert_eq!(m.highlight, Some(NewScreenshot));
        m.key(TrayKey::Up);
        assert_eq!(m.highlight, Some(Shortcuts));
        m.key(TrayKey::Up);
        assert_eq!(m.highlight, Some(Quit));
        m.key(TrayKey::Down);
        assert_eq!(m.highlight, Some(Shortcuts));
        m.key(TrayKey::End);
        assert_eq!(m.highlight, Some(Quit));
        m.key(TrayKey::Home);
        assert_eq!(m.highlight, Some(Shortcuts));
        assert_eq!(m.key(TrayKey::Escape), TrayResponse::Close);
        m.key(TrayKey::End);
        assert_eq!(m.key(TrayKey::Enter), TrayResponse::Picked(Quit));
    }

    #[test]
    fn the_switch_turns_over_and_the_menu_stays() {
        let mut m = tray_menu(content(false), 100);
        m.key(TrayKey::Home);
        assert_eq!(
            m.key(TrayKey::Space),
            TrayResponse::Picked(TrayItem::Shortcuts)
        );
        assert!(m.content.paused);
        // A click on the header row turns it back.
        let header = m.row(TrayItem::Shortcuts).unwrap_or_default();
        let at = Point {
            x: header.right - 20,
            y: header.top + 20,
        };
        m.press(at);
        assert_eq!(m.release(at), TrayResponse::Picked(TrayItem::Shortcuts));
        assert!(!m.content.paused);
    }

    #[test]
    fn a_click_picks_only_where_it_started() {
        let mut m = tray_menu(content(false), 100);
        let mid = |r: Rect| Point {
            x: (r.left + r.right) / 2,
            y: (r.top + r.bottom) / 2,
        };
        let settings = mid(m.row(TrayItem::Settings).unwrap_or_default());
        let quit = mid(m.row(TrayItem::Quit).unwrap_or_default());
        assert_eq!(m.press(settings), TrayResponse::Changed);
        assert_eq!(m.pressed, Some(TrayItem::Settings));
        // Let go over another row: nothing is picked.
        assert_eq!(m.release(quit), TrayResponse::Changed);
        assert_eq!(m.pressed, None);
        m.press(quit);
        assert_eq!(m.release(quit), TrayResponse::Picked(TrayItem::Quit));
        // The padding and the dividers pick nothing.
        assert_eq!(m.hit(Point { x: 1, y: 1 }), None);
    }

    #[test]
    fn it_opens_above_the_icon_and_flips_where_there_is_no_room() {
        let size = Size { w: 292, h: 230 };
        let work = Rect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1032,
        };
        // Taskbar at the bottom: above the icon, 8 clear of it, starting at the click.
        let icon = Rect {
            left: 1700,
            top: 1036,
            right: 1732,
            bottom: 1076,
        };
        let (r, above) = place_tray_menu(Point { x: 1710, y: 1050 }, Some(icon), size, work, 100);
        assert!(above);
        assert_eq!((r.left, r.bottom), (1418, 1028));
        let (r, _) = place_tray_menu(Point { x: 1000, y: 1050 }, Some(icon), size, work, 100);
        assert_eq!(r.left, 1000);
        // Taskbar at the top, a second monitor at 150 % left of the first: below.
        let work = Rect {
            left: -2560,
            top: 72,
            right: 0,
            bottom: 1440,
        };
        let icon = Rect {
            left: -300,
            top: 6,
            right: -252,
            bottom: 66,
        };
        let size = Size { w: 438, h: 345 };
        let (r, above) = place_tray_menu(Point { x: -280, y: 30 }, Some(icon), size, work, 150);
        assert!(!above);
        assert_eq!((r.left, r.top, r.right), (-718, 78, -280));
        // No rect from the shell: the click stands in for it.
        let (r, above) = place_tray_menu(Point { x: -2600, y: 1400 }, None, size, work, 150);
        assert!(above);
        assert_eq!((r.left, r.bottom), (-2560, 1388));
    }
}
