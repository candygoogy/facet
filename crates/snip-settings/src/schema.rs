//! The settings schema, its defaults, and reading and writing the TOML text.
//!
//! Every section has `#[serde(default)]`, so a missing key takes its default. Unknown keys
//! and sections are ignored. Checks that serde can't express run after deserialising.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use toml::{Table, Value};

use crate::shortcut::{Key, Shortcut};

/// The whole settings file.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// `[general]`.
    pub general: General,
    /// `[shortcuts]`.
    pub shortcuts: Shortcuts,
    /// `[screenshots]`.
    pub screenshots: Screenshots,
    /// `[recording]`.
    pub recording: Recording,
    /// `[text]`: text recognition.
    pub text: TextRecognition,
}

/// `[general]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct General {
    /// Start at sign-in through the per-user startup entry. Default on.
    pub start_at_sign_in: bool,
    /// Show an icon in the notification area. Default off.
    pub tray_icon: bool,
    /// Offer Facet in File Explorer for pictures and MP4 videos.
    pub open_with: bool,
    /// The first-run page has been shown. Default off.
    pub first_run_done: bool,
    /// Core's shortcuts are paused (Pause / Resume), kept across restarts. Default off.
    pub paused: bool,
    /// Whether Facet may go online: only the updater does, and only on `on`. Default `ask`.
    pub online: Online,
    /// The version whose news "Not now" put away in Facet's window ("0.7.1"). Default none.
    pub update_not_now: String,
}

impl Default for General {
    fn default() -> Self {
        Self {
            start_at_sign_in: true,
            tray_icon: false,
            open_with: false,
            first_run_done: false,
            paused: false,
            online: Online::Ask,
            update_not_now: String::new(),
        }
    }
}

/// "Allow Facet to go online", written `ask`, `off` or `on`.
///
/// Only the word `on` allows it. Anything else in the file (a later version's word, a number,
/// `true`) reads as `Off`, and is no wrong value, which would keep the setting in use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Online {
    /// Not asked yet: as off, and Facet's window asks once.
    #[default]
    Ask,
    /// Never, and no question.
    Off,
    /// The updater may ask GitHub for a new version.
    On,
}

impl Online {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Online::Ask => "ask",
            Online::Off => "off",
            Online::On => "on",
        }
    }
}

impl<'de> Deserialize<'de> for Online {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(match toml::Value::deserialize(d)?.as_str() {
            Some("on") => Online::On,
            Some("ask") => Online::Ask,
            _ => Online::Off,
        })
    }
}

/// `[shortcuts]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Shortcuts {
    /// The screenshot key. Default `Win+Shift+S`.
    pub screenshot: Shortcut,
    /// The record key. Default `Win+Shift+R`.
    pub record: Shortcut,
    /// The Text extractor's key. Default `Win+Shift+T`, as Snipping Tool's.
    pub text_extractor: Shortcut,
    /// The colour picker's key: the overlay opens straight in the colour picker. Default
    /// `Win+Shift+C` (Windows has no Win+Shift+C; PowerToys' Color Picker defaults to it).
    pub color_picker: Shortcut,
    /// Take the screenshot key over from Windows. Default on.
    pub take_screenshot_key: bool,
    /// Take the record key over from Windows. Default on.
    pub take_record_key: bool,
    /// Take PrtScn over from Windows. Default on.
    pub take_print_screen: bool,
    /// What plain PrtScn does once taken: off (the default) opens the overlay, as Windows
    /// and Snipping Tool do; on takes the whole screen at once, with no overlay.
    pub print_screen_full_screen: bool,
    /// Take Alt+PrtScn over from Windows to capture the active window at once through
    /// Facet, with clipboard, auto-save, sound, pointer setting and HDR conversion. Default
    /// on; off leaves Alt+PrtScn to Windows and shows Facet's copy toast only.
    pub take_window_key: bool,
    /// Take the Text extractor's key over from Windows. Default on; it is left alone
    /// anyway while `[text] enabled` is off.
    pub take_text_key: bool,
    /// Take the colour picker's key before other programs see it. Default on.
    pub take_picker_key: bool,
    /// Take the key of "Pin from clipboard" ([`Shortcuts::pin_clipboard`]) before other
    /// programs see it. Default off; it is left alone anyway while `[screenshots] pins` is
    /// off or no key is set.
    pub take_pin_clipboard_key: bool,
    /// "Always use this tool for Win+Shift+S": snip registers as a handler of
    /// `ms-screenclip:` links, so the key opens snip also over administrator windows, where
    /// the hook can't see it, once the user picks snip in Default apps. Default off.
    pub always_win_shift_s: bool,
    /// An extra screenshot key of the user's own. Default none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra_screenshot: Option<Shortcut>,
    /// An extra record key of the user's own. Default none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra_record: Option<Shortcut>,
    /// The key of "Pin from clipboard": the picture on the clipboard is pinned to the
    /// screen. Default none (Snipaste's F3 is Find next in most programs), and bound only
    /// with `take_pin_clipboard_key` on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pin_clipboard: Option<Shortcut>,
}

impl Default for Shortcuts {
    fn default() -> Self {
        let win_shift = |letter| Shortcut {
            ctrl: false,
            alt: false,
            shift: true,
            win: true,
            key: Key::Letter(letter),
        };
        Self {
            screenshot: win_shift('S'),
            record: win_shift('R'),
            text_extractor: win_shift('T'),
            color_picker: win_shift('C'),
            take_screenshot_key: true,
            take_record_key: true,
            take_print_screen: true,
            print_screen_full_screen: false,
            take_window_key: true,
            take_text_key: true,
            take_picker_key: true,
            take_pin_clipboard_key: false,
            always_win_shift_s: false,
            extra_screenshot: None,
            extra_record: None,
            pin_clipboard: None,
        }
    }
}

/// `[screenshots]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Screenshots {
    /// Quick markup after a selection; the overlay's switch, remembered here across
    /// restarts. Default on; off takes the capture when the mouse is
    /// released.
    pub quick_markup: bool,
    /// The selection mode the overlay opens in; the last one used. Default Rectangle.
    pub mode: ModeName,
    /// Include the mouse pointer as it was when the screen froze. Default off.
    pub pointer: bool,
    /// Save every screenshot to `folder` too, besides the clipboard. Default on, as
    /// Snipping Tool's "Automatically save original screenshots".
    pub auto_save: bool,
    /// Where auto-saved screenshots go. Empty means the Windows Screenshots folder.
    pub folder: String,
    /// The auto-save file format. Default PNG.
    pub format: ImageFormat,
    /// Seconds the corner preview stays. Default 4; values outside 1 to 30 are clamped.
    pub preview_seconds: u8,
    /// Show the corner preview after a capture or a recording that went well. Default on.
    /// This key and the three beside it govern recordings too; Settings shows them on the
    /// General page, under Notifications.
    pub preview: bool,
    /// Show the corner preview when a capture was not copied or saved, or came out all
    /// black, or a recording had a problem, also with `preview` off. Default on.
    pub preview_errors: bool,
    /// What shows after a capture or a recording (and after an error) while `preview`
    /// (`preview_errors`) allows it: Windows' own notification, as Snipping Tool's (the
    /// default), or snip's corner card.
    pub notification: Notification,
    /// Play the Windows notification sound when the capture is on the clipboard. Default on.
    pub sound: bool,
    /// Show the "Screenshot copied to clipboard" toast at the top of the screen when the
    /// capture is on the clipboard. Default on.
    pub copied_toast: bool,
    /// In the editor, put the edited picture on the clipboard after each finished edit, as
    /// Snipping Tool's "Automatically copy changes". Default on.
    pub auto_copy_edits: bool,
    /// The colour picker's "Copy on click": a click on a pixel copies its colour at once.
    /// Default on; the toggle on the picker's bar writes it.
    pub picker_copy_on_click: bool,
    /// The format "Copy on click" copies in. Default `last`: the format last copied by
    /// hand (HEX until then).
    pub picker_copy_format: PickerCopyFormat,
    /// When the magnifier shows while a zone is chosen:
    /// a lens centred on the pixel it magnifies (the moving corner, or the
    /// pointer before the press), ×6 by default (Ctrl+wheel: ×4, ×6, ×10), with that pixel's
    /// "x, y" under it. Default `ctrl`. An older file's bool still reads: `true` as `auto`,
    /// `false` (the old default) as `ctrl`.
    pub selection_magnifier: MagnifierMode,
    /// While Ctrl shows the lens (`selection_magnifier = "ctrl"`), the pointer moves at a
    /// quarter of its speed, for placing an edge on a pixel. Default on.
    pub magnifier_slow_pointer: bool,
    /// How many times the overlay has shown its "Hold Ctrl to look closer" hint; it stops
    /// at 3, and sets 3 once Ctrl has been used. Default 0. Not in the Settings window.
    pub magnifier_hint_shown: u8,
    /// The tool a new capture and a new editor start with. Default `last`: the
    /// tool last chosen in either, `last_tool`.
    pub start_tool: StartTool,
    /// The tool last chosen on the overlay or in an editor; snip writes it, a moment after
    /// the choice. Default Select (the first time ever).
    pub last_tool: ToolName,
    /// Combined capture mode: select an area first, then copy, mark up, scan text or record it
    /// without switching modes upfront. Default off.
    pub unified_overlay: bool,
    /// Land selection edges on nearby window or image borders while dragging slowly or on
    /// release; hold Ctrl to place by hand. Default off.
    pub magnetic_edges: bool,
    /// What a hover in Rectangle mode lights and a click takes: windows, their child windows
    /// and UI Automation parts (the default), windows and child windows only, or nothing.
    pub rectangle_zones: RectangleZones,
    /// When a zone lights in Rectangle mode: once the pointer settles on it (the default),
    /// or under every move, also while the pointer only travels.
    pub zones_light: ZonesLight,
    /// How many times the overlay has shown its "Scroll to pick a larger or smaller part"
    /// hint over a zone with levels; it stops at 3, and sets 3 once the wheel has stepped a
    /// level. Default 0. Not in the Settings window.
    pub zones_hint_shown: u8,
    /// How many times a pin has shown its "Ctrl + scroll to zoom" hint; it stops at 3, and sets 3
    /// once a pin has been zoomed. Default 0. Not in the Settings window.
    pub pin_hint_shown: u8,
    /// Pin to screen: Quick markup's Pin button, Ctrl+T on the overlay and in the editor,
    /// the editor's "Pin to screen", "Pin from clipboard" and the pin rows of the tray menu.
    /// Default on; off hides them all and closes the pins that are open.
    pub pins: bool,
}

impl Default for Screenshots {
    fn default() -> Self {
        Self {
            quick_markup: true,
            mode: ModeName::Rectangle,
            pointer: false,
            auto_save: true,
            folder: String::new(),
            format: ImageFormat::Png,
            preview_seconds: 4,
            preview: true,
            preview_errors: true,
            notification: Notification::Windows,
            sound: true,
            copied_toast: true,
            auto_copy_edits: true,
            picker_copy_on_click: true,
            picker_copy_format: PickerCopyFormat::Last,
            selection_magnifier: MagnifierMode::Ctrl,
            magnifier_slow_pointer: true,
            magnifier_hint_shown: 0,
            start_tool: StartTool::Last,
            last_tool: ToolName::Select,
            unified_overlay: false,
            magnetic_edges: false,
            rectangle_zones: RectangleZones::Parts,
            zones_light: ZonesLight::Settled,
            zones_hint_shown: 0,
            pin_hint_shown: 0,
            pins: true,
        }
    }
}

/// `[recording]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Recording {
    /// Screen recording is available. Default on.
    pub enabled: bool,
    /// Frames per second: 30 or 60. Default 60.
    pub fps: u8,
    /// Record the system sound. Default on.
    pub system_sound: bool,
    /// Record the microphone. Default off.
    pub microphone: bool,
    /// Show the mouse pointer in the video. Default on.
    pub pointer: bool,
    /// Count down 3-2-1 before recording. Default on.
    pub countdown: bool,
    /// Save every recording to `folder`, as Snipping Tool's "Automatically save screen
    /// recordings". Default on. Off writes it to Facet's temporary recordings folder
    /// instead and copies it to the clipboard when it stops.
    pub auto_save: bool,
    /// Where recordings go. Empty means the Windows `Videos\Screen Recordings` folder.
    pub folder: String,
    /// What follows a recording the user stopped: its clip window, as Snipping Tool opens
    /// it (the default), or the notice `[screenshots] notification` names.
    pub after_stop: AfterStop,
    /// Full-screen game mode: when recording starts over a full-screen game, skip the
    /// overlay, hide the interactive toolbar/border so nothing steals clicks or breaks
    /// Direct Flip, and keep the clip window from stealing focus at Stop. Default on.
    pub game_mode: bool,
    /// On-screen status indicator during a full-screen game recording (`indicator`, `toast`,
    /// or `off`). Default `indicator` (brief pill on start and stop, tiny corner dot while
    /// live).
    pub game_hud: GameHudMode,
    /// Play a subtle start/stop chime during full-screen game recordings (outside the
    /// recorded audio). Default on.
    pub game_sound_cue: bool,
    /// Save full-screen game clips to the recordings folder (and still copy to the clipboard)
    /// even when desktop `auto_save` is off, so clips recorded mid-match are never lost on a
    /// later copy. Default on.
    pub game_always_save: bool,
}

impl Default for Recording {
    fn default() -> Self {
        Self {
            enabled: true,
            fps: 60,
            system_sound: true,
            microphone: false,
            pointer: true,
            countdown: true,
            auto_save: true,
            folder: String::new(),
            after_stop: AfterStop::Review,
            game_mode: true,
            game_hud: GameHudMode::Indicator,
            game_sound_cue: true,
            game_always_save: true,
        }
    }
}

/// `[text]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TextRecognition {
    /// Text recognition is available. Default on.
    pub enabled: bool,
    /// The Text extractor's "Automatically copy text": the area's text goes to the
    /// clipboard when the drag ends and the overlay closes. Default off, as in Snipping
    /// Tool: the words stay highlighted to pick what to copy. The switch on its capture
    /// bar writes it.
    pub extractor_auto_copy: bool,
    /// The Text extractor's "Remove line breaks": the text it copies is one line, the lines
    /// joined by spaces. Default on; the switch on its capture bar writes it.
    pub extractor_remove_line_breaks: bool,
    /// Words and QR codes a thick, solid pen line covers stay out of copied text, as those
    /// under a black box always do. Default on.
    pub pen_hides_words: bool,
}

impl Default for TextRecognition {
    fn default() -> Self {
        Self {
            enabled: true,
            extractor_auto_copy: false,
            extractor_remove_line_breaks: true,
            pen_hides_words: true,
        }
    }
}

/// A selection mode, written `rectangle`, `window`, `full-screen` or `freeform`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ModeName {
    /// Drag a rectangle.
    #[default]
    Rectangle,
    /// Pick a window.
    Window,
    /// The whole monitor under the mouse.
    FullScreen,
    /// Draw a closed shape.
    Freeform,
}

impl Screenshots {
    /// The area selected on Home and in Settings.
    pub fn area(&self) -> ModeName {
        self.mode
    }

    /// Set the area selected on Home and in Settings.
    pub fn set_area(&mut self, area: ModeName) {
        self.mode = area;
    }
}

impl ModeName {
    /// The name as settings.toml writes it.
    pub fn as_str(self) -> &'static str {
        match self {
            ModeName::Rectangle => "rectangle",
            ModeName::Window => "window",
            ModeName::FullScreen => "full-screen",
            ModeName::Freeform => "freeform",
        }
    }
}

/// What shows after a capture, written `windows` or `card`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Notification {
    /// A Windows notification, as Snipping Tool's: the two lines, the picture and
    /// "Mark up"; Windows decides where and how long, and keeps it in the
    /// notification centre.
    #[default]
    Windows,
    /// snip's own corner card, for `preview_seconds`.
    Card,
}

impl Notification {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Notification::Windows => "windows",
            Notification::Card => "card",
        }
    }
}

/// What follows a recording the user stopped, written `review` or `notify`. A recording
/// that stopped by itself always ends with its message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AfterStop {
    /// The clip opens in its clip window, in front, as Snipping Tool's does; no notice.
    #[default]
    Review,
    /// The notice "Screen recording saved", as `[screenshots] notification` says.
    Notify,
}

impl AfterStop {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            AfterStop::Review => "review",
            AfterStop::Notify => "notify",
        }
    }
}

/// On-screen status indicator during a full-screen game recording, written `indicator`,
/// `toast` or `off`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GameHudMode {
    /// Brief pill on start and stop, collapsing into a small corner dot while recording.
    #[default]
    Indicator,
    /// Brief pill on start and stop only; completely hidden while recording.
    Toast,
    /// No on-screen indicator while recording a full-screen game.
    Off,
}

impl GameHudMode {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            GameHudMode::Indicator => "indicator",
            GameHudMode::Toast => "toast",
            GameHudMode::Off => "off",
        }
    }
}

/// The colour format "Copy on click" copies in, written `last`, `hex` or `rgb`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PickerCopyFormat {
    /// The format of the value last copied by hand from the picker's bar; HEX until then.
    #[default]
    Last,
    /// Always HEX, `#RRGGBB`.
    Hex,
    /// Always RGB, `rgb(r, g, b)`.
    Rgb,
}

impl PickerCopyFormat {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            PickerCopyFormat::Last => "last",
            PickerCopyFormat::Hex => "hex",
            PickerCopyFormat::Rgb => "rgb",
        }
    }
}

/// What Rectangle mode offers under the pointer, written `parts`, `windows` or `off`.
///
/// An unknown word reads as the default, so a file from a later version still opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RectangleZones {
    /// Windows, child windows and the UI Automation parts of the window under the pointer.
    #[default]
    Parts,
    /// Windows and child windows only.
    Windows,
    /// No zones: Rectangle mode only draws.
    Off,
}

impl RectangleZones {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            RectangleZones::Parts => "parts",
            RectangleZones::Windows => "windows",
            RectangleZones::Off => "off",
        }
    }
}

impl<'de> Deserialize<'de> for RectangleZones {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl serde::de::Visitor<'_> for Visitor {
            type Value = RectangleZones;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("`parts`, `windows` or `off`")
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<RectangleZones, E> {
                Ok(match v {
                    "windows" => RectangleZones::Windows,
                    "off" => RectangleZones::Off,
                    _ => RectangleZones::Parts,
                })
            }
        }
        d.deserialize_str(Visitor)
    }
}

/// When a zone lights in Rectangle mode, written `settled` or `always`.
///
/// An unknown word reads as the default, so a file from a later version still opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ZonesLight {
    /// Once the pointer slows down on it or rests: travelling lights nothing.
    #[default]
    Settled,
    /// Under every move, the pointer travelling or not.
    Always,
}

impl ZonesLight {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            ZonesLight::Settled => "settled",
            ZonesLight::Always => "always",
        }
    }
}

impl<'de> Deserialize<'de> for ZonesLight {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl serde::de::Visitor<'_> for Visitor {
            type Value = ZonesLight;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("`settled` or `always`")
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<ZonesLight, E> {
                Ok(match v {
                    "always" => ZonesLight::Always,
                    _ => ZonesLight::Settled,
                })
            }
        }
        d.deserialize_str(Visitor)
    }
}

/// When the magnifier shows while a zone is chosen, written `off`, `ctrl` or `auto`.
///
/// Reads a bool too, as older files wrote the key: `true` (it showed by itself) as `Auto`,
/// `false` as `Ctrl`, so a file that kept the old default gets the new one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum MagnifierMode {
    /// Never.
    Off,
    /// While Ctrl is held, and on an arrow-key nudge.
    #[default]
    Ctrl,
    /// By itself, when the pointer slows down during a drag.
    Auto,
}

impl MagnifierMode {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            MagnifierMode::Off => "off",
            MagnifierMode::Ctrl => "ctrl",
            MagnifierMode::Auto => "auto",
        }
    }
}

impl<'de> Deserialize<'de> for MagnifierMode {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl serde::de::Visitor<'_> for Visitor {
            type Value = MagnifierMode;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("`off`, `ctrl` or `auto`")
            }
            fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<MagnifierMode, E> {
                Ok(if v {
                    MagnifierMode::Auto
                } else {
                    MagnifierMode::Ctrl
                })
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<MagnifierMode, E> {
                match v {
                    "off" => Ok(MagnifierMode::Off),
                    "ctrl" => Ok(MagnifierMode::Ctrl),
                    "auto" => Ok(MagnifierMode::Auto),
                    _ => Err(E::unknown_variant(v, &["off", "ctrl", "auto"])),
                }
            }
        }
        d.deserialize_any(Visitor)
    }
}

/// A tool a capture or an editor can start with, written `select`, `pen`, `highlighter`,
/// `shapes` or `blur`. Never the eraser, the crop or the colour picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolName {
    /// Select.
    #[default]
    Select,
    /// Ballpoint pen.
    Pen,
    /// Highlighter.
    Highlighter,
    /// Shapes.
    Shapes,
    /// Blur.
    Blur,
}

impl ToolName {
    /// The name as settings.toml writes it.
    pub fn as_str(self) -> &'static str {
        match self {
            ToolName::Select => "select",
            ToolName::Pen => "pen",
            ToolName::Highlighter => "highlighter",
            ToolName::Shapes => "shapes",
            ToolName::Blur => "blur",
        }
    }
}

/// `start_tool`: `last` (the tool last chosen) or a fixed tool, written as [`ToolName`]s are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StartTool {
    /// The tool last chosen on the overlay or in an editor (`last_tool`).
    #[default]
    Last,
    /// Always Select.
    Select,
    /// Always the pen.
    Pen,
    /// Always the highlighter.
    Highlighter,
    /// Always Shapes.
    Shapes,
    /// Always Blur.
    Blur,
}

impl StartTool {
    /// The tool it fixes; `None` for `last`.
    pub fn fixed(self) -> Option<ToolName> {
        match self {
            StartTool::Last => None,
            StartTool::Select => Some(ToolName::Select),
            StartTool::Pen => Some(ToolName::Pen),
            StartTool::Highlighter => Some(ToolName::Highlighter),
            StartTool::Shapes => Some(ToolName::Shapes),
            StartTool::Blur => Some(ToolName::Blur),
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            StartTool::Last => "last",
            StartTool::Select => "select",
            StartTool::Pen => "pen",
            StartTool::Highlighter => "highlighter",
            StartTool::Shapes => "shapes",
            StartTool::Blur => "blur",
        }
    }
}

/// `text` (a settings file) with `key = value` in `[section]`: the key's line rewritten
/// where it is (keeping its trailing comment), else the line added after the section's last
/// line that holds something, else the section added at the end. Every other line, comment
/// and blank stays as it was; the file's line endings are kept. `value` is TOML as written
/// (`true`, `"hex"`).
pub fn set_value(text: &str, section: &str, key: &str, value: &str) -> String {
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut in_section = false;
    let mut found_section = false;
    let mut replace_at = None;
    let mut insert_after = 0usize;
    let mut last_non_empty = false;
    for (i, l) in text.lines().enumerate() {
        last_non_empty = !l.trim().is_empty();
        if in_section {
            if l.trim_start().starts_with('[') {
                in_section = false;
            } else if replace_at.is_none() && is_key(l, key) {
                replace_at = Some(i);
            } else if last_non_empty {
                insert_after = i;
            }
        } else if !found_section && is_header(l, section) {
            found_section = true;
            in_section = true;
            insert_after = i;
        }
    }
    let mut out = String::with_capacity(text.len() + section.len() + key.len() + value.len() + 16);
    let write_kv = |out: &mut String| {
        out.push_str(key);
        out.push_str(" = ");
        out.push_str(value);
    };
    for (i, l) in text.lines().enumerate() {
        if replace_at == Some(i) {
            write_kv(&mut out);
            if let Some((gap, comment)) = line_comment(l) {
                out.push_str(if gap.is_empty() { " " } else { gap });
                out.push_str(comment);
            }
            out.push_str(newline);
        } else {
            out.push_str(l);
            out.push_str(newline);
            if found_section && replace_at.is_none() && i == insert_after {
                write_kv(&mut out);
                out.push_str(newline);
            }
        }
    }
    if !found_section {
        if last_non_empty {
            out.push_str(newline);
        }
        out.push('[');
        out.push_str(section);
        out.push(']');
        out.push_str(newline);
        write_kv(&mut out);
        out.push_str(newline);
    }
    out
}

/// `text` with the line of `key` in `[section]` removed, for an optional key set back to
/// none. Every other line, comment and blank stays as it was and the line endings are kept;
/// text without the key comes back unchanged.
pub fn remove_value(text: &str, section: &str, key: &str) -> String {
    let mut in_section = false;
    let mut found_section = false;
    let mut remove_at = None;
    for (i, l) in text.lines().enumerate() {
        if in_section {
            if l.trim_start().starts_with('[') {
                break;
            }
            if is_key(l, key) {
                remove_at = Some(i);
                break;
            }
        } else if !found_section && is_header(l, section) {
            found_section = true;
            in_section = true;
        }
    }
    let Some(remove_at) = remove_at else {
        return text.to_owned();
    };
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out = String::with_capacity(text.len());
    for (i, l) in text.lines().enumerate() {
        if i != remove_at {
            out.push_str(l);
            out.push_str(newline);
        }
    }
    out
}

/// Whether `line` is the header of `section`, written as TOML allows: `[name]`,
/// `[ name ]`, `["name"]` or `['name']`, with or without a trailing `# comment`. A UTF-8
/// byte order mark at the start of the file is not part of the first line's text.
fn is_header(line: &str, section: &str) -> bool {
    let t = line.trim_start_matches('\u{FEFF}').trim();
    let Some(inner) = t.strip_prefix('[') else {
        return false;
    };
    if inner.starts_with('[') {
        return false; // an array of tables
    }
    let Some((name, rest)) = split_key(inner.trim_start()) else {
        return false;
    };
    let Some(after) = rest.trim_start().strip_prefix(']') else {
        return false;
    };
    let after = after.trim_start();
    name == section && (after.is_empty() || after.starts_with('#'))
}

/// Whether `line` sets `key`, written bare (`key =`) or quoted (`"key" =`, `'key' =`).
fn is_key(line: &str, key: &str) -> bool {
    split_key(line.trim_start())
        .is_some_and(|(name, rest)| name == key && rest.trim_start().starts_with('='))
}

/// The key at the start of `t` (bare, or in basic or literal quotes, the quotes dropped)
/// and the text after it; `None` if `t` starts with no key.
fn split_key(t: &str) -> Option<(&str, &str)> {
    for quote in ['"', '\''] {
        if let Some(rest) = t.strip_prefix(quote) {
            let close = rest.find(quote)?;
            return Some((&rest[..close], &rest[close + 1..]));
        }
    }
    let len = t
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
        .unwrap_or(t.len());
    (len > 0).then(|| (&t[..len], &t[len..]))
}

/// The trailing comment of a `key = value` line, as the spaces before it and the comment
/// from its `#`: the first `#` outside a quoted string after the `=`. `None` without one.
/// Strings may be in single or triple quotes (`'''it's'''`, which the writer uses for a
/// value holding both `'` and `\`); only basic (`"`) strings have escapes. Every delimiter
/// is ASCII, so walking bytes never splits a character.
fn line_comment(line: &str) -> Option<(&str, &str)> {
    let b = line.as_bytes();
    let mut i = line.find('=')? + 1;
    while i < b.len() {
        match b[i] {
            q @ (b'"' | b'\'') if b[i..].starts_with(&[q, q, q]) => {
                i = quoted_end(b, i + 3, q, 3);
            }
            q @ (b'"' | b'\'') => i = quoted_end(b, i + 1, q, 1),
            b'#' => {
                let before = line[..i].trim_end();
                return Some((&line[before.len()..i], &line[i..]));
            }
            _ => i += 1,
        }
    }
    None
}

/// Where a string opened by `n` (1 or 3) quotes `q` before `from` ends: just past its
/// closing quotes, or `b.len()` if it never closes. A triple-quoted string's closing run
/// may be longer than three (up to two quotes belong to the value), so the whole run counts.
fn quoted_end(b: &[u8], from: usize, q: u8, n: usize) -> usize {
    let mut j = from;
    while j < b.len() {
        if q == b'"' && b[j] == b'\\' {
            j += 2;
        } else if b[j] == q {
            let run = b[j..].iter().take_while(|&&c| c == q).count();
            if n == 1 {
                return j + 1;
            }
            if run >= n {
                return j + run;
            }
            j += run;
        } else {
            j += 1;
        }
    }
    b.len()
}

/// An image file format, written `png` or `jpg`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageFormat {
    /// PNG.
    #[default]
    Png,
    /// JPEG.
    Jpg,
}

impl ImageFormat {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            ImageFormat::Png => "png",
            ImageFormat::Jpg => "jpg",
        }
    }
}

/// Why the settings text could not be used.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SettingsError {
    /// The text is not valid TOML, for example a half-written file.
    #[error("settings file, line {line}: {message}")]
    Syntax {
        /// The line of the error, counted from 1; 0 if the parser gave no position.
        line: usize,
        /// What the parser reported.
        message: String,
    },
    /// A value has the wrong type or is out of range.
    #[error("settings file, {key}: {message}")]
    Invalid {
        /// The key's full name, such as `recording.fps`.
        key: String,
        /// What is wrong with the value.
        message: String,
    },
}

/// Reads the settings text. Missing keys take their defaults; unknown keys are ignored.
pub fn parse(text: &str) -> Result<Settings, SettingsError> {
    // Fast path: deserialize directly into `Settings` without building an intermediate
    // `toml::Table` or cloning each section's map. Only on failure do we fall back to the
    // table walk to report the exact syntax line or offending `section.key`.
    if let Ok(settings) = toml::from_str::<Settings>(text) {
        return validate(settings);
    }
    parse_table(&parse_toml(text)?)
}

fn parse_toml(text: &str) -> Result<Table, SettingsError> {
    text.parse().map_err(|e: toml::de::Error| {
        let line = e.span().map_or(0, |span| {
            let before = text.as_bytes().get(..span.start).unwrap_or(text.as_bytes());
            before.iter().filter(|&&b| b == b'\n').count() + 1
        });
        SettingsError::Syntax {
            line,
            message: e.message().trim().to_owned(),
        }
    })
}

/// Settings read from a file that may hold wrong values ([`read`]).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Reading {
    /// Every value that could be used; the default for each wrong one.
    pub settings: Settings,
    /// The keys with a wrong value, by their full names (`recording.fps`; `recording` when
    /// the whole section is something else), in the file's order. Never a value.
    pub wrong: Vec<String>,
    /// What the text says, as it says it.
    pub(crate) says: Table,
}

impl From<Settings> for Reading {
    fn from(settings: Settings) -> Self {
        Reading {
            says: Table::try_from(&settings).unwrap_or_default(),
            settings,
            wrong: Vec::new(),
        }
    }
}

impl Reading {
    /// Last editor frame choices. Absent or invalid on disk means keep the current
    /// choices, or use defaults at startup. Never enables Frame on a new picture.
    pub fn frame_style(&self) -> Option<crate::frame::Style> {
        crate::frame::Style::from_value(self.says(("screenshots", "frame"))?)
    }

    /// The `last_tool` the text names.
    pub fn last_tool(&self) -> Option<ToolName> {
        let tool = self.settings.screenshots.last_tool;
        let named = self.says(("screenshots", "last_tool"))?.as_str()?;
        (named == tool.as_str()).then_some(tool)
    }

    /// What the text says for `key` of `section`, as it says it.
    pub(crate) fn says(&self, (section, key): (&str, &str)) -> Option<&Value> {
        self.says.get(section)?.get(key)
    }

    /// The settings, with what `current` has for each wrong key in place of the default: a
    /// slip in the file changes nothing that is in use.
    pub fn keeping(self, current: &Settings) -> Settings {
        // A clean file has already been parsed and normalized. A caller can
        // also build or edit a Reading by hand, so keep the round trip for
        // keys or preview durations that parsing could change.
        let seconds = self.settings.screenshots.preview_seconds;
        if self.wrong.is_empty()
            && seconds == preview_seconds(seconds)
            && self.settings.shortcuts.has_canonical_keys()
        {
            return self.settings;
        }
        let tables = (Table::try_from(&self.settings), Table::try_from(current));
        let (Ok(mut table), Ok(now)) = tables else {
            return self.settings;
        };
        for name in &self.wrong {
            // A key, or a whole section.
            let (section, key) = name.split_once('.').unwrap_or((name, ""));
            // An invalid opt-in must never keep Explorer registration enabled.
            let kept = |k: &str| {
                (key.is_empty() || k == key) && !(section == "general" && k == "open_with")
            };
            if let Some(Value::Table(into)) = table.get_mut(section)
                && let Some(Value::Table(from)) = now.get(section)
            {
                into.retain(|k, _| !kept(k));
                into.extend(from.clone().into_iter().filter(|(k, _)| kept(k)));
            }
        }
        parse_table(&table).unwrap_or(self.settings)
    }
}

/// Reads the settings text as [`parse`] does, except that a wrong value costs only itself:
/// it takes its default and its key is named. An error only for text that is no TOML at all.
pub fn read(text: &str) -> Result<Reading, SettingsError> {
    let says = parse_toml(text)?;
    let mut table = std::borrow::Cow::Borrowed(&says);
    let mut wrong = Vec::new();
    // One wrong value at a time, as `parse_table` names the first it meets; at most one turn
    // for each key there is.
    let keys: usize = table
        .values()
        .map(|v| 1 + v.as_table().map_or(0, Table::len))
        .sum();
    for _ in 0..=keys {
        match parse_table(&table) {
            Ok(settings) => {
                return Ok(Reading {
                    settings,
                    wrong,
                    says,
                });
            }
            Err(SettingsError::Invalid { key, message }) => {
                let table = table.to_mut();
                let gone = match key.split_once('.') {
                    Some((section, name)) => table
                        .get_mut(section)
                        .and_then(|s| s.as_table_mut())
                        .and_then(|s| s.remove(name)),
                    None => table.remove(&key),
                };
                if gone.is_none() {
                    return Err(SettingsError::Invalid { key, message });
                }
                wrong.push(key);
            }
            Err(e) => return Err(e),
        }
    }
    Err(SettingsError::Invalid {
        key: String::new(),
        message: "no value could be read".to_owned(),
    })
}

fn validate(mut settings: Settings) -> Result<Settings, SettingsError> {
    if !matches!(settings.recording.fps, 30 | 60) {
        return Err(SettingsError::Invalid {
            key: "recording.fps".to_owned(),
            message: format!("must be 30 or 60, not {}", settings.recording.fps),
        });
    }
    settings.screenshots.preview_seconds = preview_seconds(settings.screenshots.preview_seconds);
    Ok(settings)
}

fn preview_seconds(seconds: u8) -> u8 {
    seconds.clamp(1, 30)
}

fn parse_table(table: &Table) -> Result<Settings, SettingsError> {
    let settings = Settings {
        general: section(table, "general")?,
        shortcuts: section(table, "shortcuts")?,
        screenshots: section(table, "screenshots")?,
        recording: section(table, "recording")?,
        text: section(table, "text")?,
    };
    validate(settings)
}

/// Mirror of [`General`] that keeps `[general] first_run_done` as `Option<bool>` so
/// [`first_run`] can validate the entire file and detect an explicit key in one pass.
#[derive(Default, Deserialize)]
#[serde(default)]
struct GeneralFirstRun {
    start_at_sign_in: bool,
    tray_icon: bool,
    open_with: bool,
    first_run_done: Option<bool>,
    paused: bool,
}

/// Mirror of [`Settings`] used by [`first_run`] to validate the file without building a
/// `toml::Table`.
#[derive(Default, Deserialize)]
#[serde(default)]
struct FirstRunProbe {
    general: GeneralFirstRun,
    shortcuts: Shortcuts,
    screenshots: Screenshots,
    recording: Recording,
    text: TextRecognition,
}

/// Where first run stands, as Core decides it once at start from the settings file as it is
/// before anything writes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirstRun {
    /// No settings file and no earlier run: a fresh install.
    NoFile,
    /// `[general] first_run_done = false`: a fresh install whose first-run page has not been
    /// finished with "Done".
    NotDone,
    /// `[general] first_run_done = true`.
    Done,
    /// A copy that ran before the key existed: a file without the key, a file that is no
    /// TOML, or no file but a `logs` folder from an earlier run. Counts as
    /// done, so an upgrade never switches an existing install's keys off.
    ExistingInstall,
}

/// Where first run stands for the settings file's text `file` (`None`: no file), with
/// `logs_exist` telling whether the data folder holds a `logs` folder (every run of Core
/// makes one). Only a file that holds a good `[general] first_run_done`, whatever else is
/// wrong in it, is read as `NotDone` or `Done`; anything else that exists is an existing
/// install.
pub fn first_run(file: Option<&str>, logs_exist: bool) -> FirstRun {
    let Some(text) = file else {
        return if logs_exist {
            FirstRun::ExistingInstall
        } else {
            FirstRun::NoFile
        };
    };
    let done = match toml::from_str::<FirstRunProbe>(text) {
        Ok(probe) => probe.general.first_run_done,
        // Another value is wrong: the key itself counts all the same.
        Err(_) => text.parse::<Table>().ok().and_then(|t| {
            let general = t.get("general")?;
            general.get("first_run_done")?.as_bool()
        }),
    };
    match done {
        Some(true) => FirstRun::Done,
        Some(false) => FirstRun::NotDone,
        None => FirstRun::ExistingInstall,
    }
}

/// Reads one section, or its default when the section is missing.
fn section<T: DeserializeOwned + Default>(table: &Table, name: &str) -> Result<T, SettingsError> {
    let Some(value) = table.get(name) else {
        return Ok(T::default());
    };
    let Some(inner) = value.as_table() else {
        return Err(SettingsError::Invalid {
            key: name.to_owned(),
            message: "must be a section".to_owned(),
        });
    };
    inner.clone().try_into::<T>().map_err(|whole| {
        // Find the key at fault: with `#[serde(default)]`, a table holding only that key
        // fails on its own.
        inner
            .iter()
            .find_map(|(key, value)| {
                let mut one = Table::new();
                one.insert(key.clone(), value.clone());
                one.try_into::<T>().err().map(|e| SettingsError::Invalid {
                    key: format!("{name}.{key}"),
                    message: e.message().trim().to_owned(),
                })
            })
            .unwrap_or_else(|| SettingsError::Invalid {
                key: name.to_owned(),
                message: whole.message().trim().to_owned(),
            })
    })
}

/// Writes the settings as TOML text that [`parse`] reads back unchanged.
pub fn to_toml(s: &Settings) -> String {
    // Every field is a bool, an integer, a string, a unit enum or a shortcut written as a
    // string, which the TOML writer always accepts; the round-trip property test guards this.
    toml::to_string(s).unwrap_or_default()
}

impl Settings {
    /// Recording is offered: while `[recording] enabled` is on. The one condition for every
    /// way in: the tray menu's and Home's New recording, the capture bar's Snip and Record
    /// switch, Core's recording keys (Win+Shift+R and the extra one) and its Record requests.
    pub fn recording_offered(&self) -> bool {
        self.recording.enabled
    }
}

/// The keys a menu shows beside its commands (the tray menu, Home's New options), each as its
/// parts (`Win`, `Shift`, `S`); empty while the key is not snip's.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MenuKeys {
    /// New screenshot's: the screenshot key, or PrtScn when only it is snip's and it opens
    /// the overlay.
    pub screenshot: Vec<String>,
    /// New recording's.
    pub record: Vec<String>,
    /// Text extractor's.
    pub text: Vec<String>,
    /// The colour picker's.
    pub color_picker: Vec<String>,
    /// Pin from clipboard's, while its key is set and taken.
    pub pin_clipboard: Vec<String>,
}

impl Shortcuts {
    fn has_canonical_keys(&self) -> bool {
        [
            Some(self.screenshot),
            Some(self.record),
            Some(self.text_extractor),
            Some(self.color_picker),
            self.extra_screenshot,
            self.extra_record,
            self.pin_clipboard,
        ]
        .into_iter()
        .flatten()
        .all(|shortcut| shortcut.key.vk().is_some())
    }

    /// The keys menus show for New screenshot, New recording, Text extractor, the colour
    /// picker and Pin from clipboard.
    pub fn menu_keys(&self) -> MenuKeys {
        let parts = |k: Shortcut| {
            let mut out = Vec::with_capacity(5);
            for (held, name) in [
                (k.win, "Win"),
                (k.ctrl, "Ctrl"),
                (k.alt, "Alt"),
                (k.shift, "Shift"),
            ] {
                if held {
                    out.push(name.to_owned());
                }
            }
            out.push(k.key.to_string());
            out
        };
        MenuKeys {
            screenshot: if self.take_screenshot_key {
                parts(self.screenshot)
            } else if self.take_print_screen && !self.print_screen_full_screen {
                vec!["PrtScn".to_string()]
            } else {
                Vec::new()
            },
            record: if self.take_record_key {
                parts(self.record)
            } else {
                Vec::new()
            },
            text: if self.take_text_key {
                parts(self.text_extractor)
            } else {
                Vec::new()
            },
            color_picker: if self.take_picker_key {
                parts(self.color_picker)
            } else {
                Vec::new()
            },
            pin_clipboard: match self.pin_clipboard {
                Some(k) if self.take_pin_clipboard_key => parts(k),
                _ => Vec::new(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Shortcut;

    #[test]
    fn the_colour_pickers_menu_keys_are_there_while_its_key_is_taken() {
        let mut keys = Shortcuts::default();
        assert_eq!(keys.menu_keys().color_picker, ["Win", "Shift", "C"]);
        keys.take_picker_key = false;
        assert!(keys.menu_keys().color_picker.is_empty());
    }

    #[test]
    fn screenshot_and_recording_pointers_are_independent() {
        let old = parse("[screenshots]\nmode = \"window\"\n").unwrap();
        assert!(!old.screenshots.pointer);
        assert!(old.recording.pointer);

        let on = parse("[screenshots]\npointer = true\n[recording]\npointer = false\n").unwrap();
        assert!(on.screenshots.pointer);
        assert!(!on.recording.pointer);
        assert_eq!(parse(&to_toml(&on)).unwrap(), on);

        let bad = read("[screenshots]\npointer = 1\n").unwrap();
        assert_eq!(bad.wrong, ["screenshots.pointer"]);
        assert!(!bad.settings.screenshots.pointer);
        assert!(bad.keeping(&on).screenshots.pointer);
    }

    #[test]
    fn take_window_key_defaults_on_and_survives_wrong_values() {
        let old = parse("[shortcuts]\ntake_print_screen = false\n").unwrap();
        assert!(old.shortcuts.take_window_key);

        let off = parse("[shortcuts]\ntake_window_key = false\n").unwrap();
        assert!(!off.shortcuts.take_window_key);
        assert_eq!(parse(&to_toml(&off)).unwrap(), off);

        let bad = read("[shortcuts]\ntake_window_key = \"yes\"\n").unwrap();
        assert_eq!(bad.wrong, ["shortcuts.take_window_key"]);
        assert!(bad.settings.shortcuts.take_window_key);
        assert!(!bad.keeping(&off).shortcuts.take_window_key);
    }

    #[test]
    fn defaults_match_spec() {
        let s = parse("").unwrap();
        assert_eq!(s, Settings::default());
        assert_eq!(parse("[future]\nx = 1\n").unwrap(), s);
        assert!(!s.screenshots.unified_overlay);
        assert!(!s.screenshots.magnetic_edges);
        assert_eq!(s.shortcuts.screenshot.to_string(), "Win+Shift+S");
        assert_eq!(s.shortcuts.record.to_string(), "Win+Shift+R");
        assert!(s.shortcuts.take_print_screen);
        assert!(!s.shortcuts.print_screen_full_screen);
        assert!(s.shortcuts.take_window_key);
        // Win+Shift+T, taken over; the words are picked by hand, as in Snipping Tool.
        assert_eq!(s.shortcuts.text_extractor.to_string(), "Win+Shift+T");
        assert!(s.shortcuts.take_text_key);
        // Win+Shift+C opens the colour picker, taken over by default.
        assert_eq!(s.shortcuts.color_picker.to_string(), "Win+Shift+C");
        assert!(s.shortcuts.take_picker_key);
        // Pin to screen is on; Pin from clipboard has no key until the user sets one, and
        // its switch is off.
        assert!(s.screenshots.pins);
        assert_eq!(s.shortcuts.pin_clipboard, None);
        assert!(!s.shortcuts.take_pin_clipboard_key);
        assert!(
            s.text.enabled && !s.text.extractor_auto_copy && s.text.extractor_remove_line_breaks
        );
        assert!(s.text.pen_hides_words);
        assert!(
            s.screenshots.quick_markup
                && s.screenshots.auto_save
                && s.screenshots.preview
                && s.screenshots.preview_errors
                && s.screenshots.sound
                && s.screenshots.copied_toast
                // Automatically copy changes.
                && s.screenshots.auto_copy_edits
                && s.screenshots.magnifier_slow_pointer
                && !s.general.tray_icon
                && !s.general.paused
                && !s.shortcuts.always_win_shift_s
        );
        assert_eq!(s.screenshots.notification, Notification::Windows);
        // Copy on click is on by default: it is more intuitive.
        assert!(s.screenshots.picker_copy_on_click);
        assert_eq!(s.screenshots.picker_copy_format, PickerCopyFormat::Last);
        // The tool last chosen, Select the first time ever.
        assert_eq!(
            (s.screenshots.start_tool, s.screenshots.last_tool),
            (StartTool::Last, ToolName::Select)
        );
        assert_eq!(
            (
                s.recording.fps,
                s.recording.system_sound,
                s.recording.microphone
            ),
            (60, true, false)
        );
        assert_eq!(s.recording.after_stop, AfterStop::Review);
        assert!(s.recording.auto_save);
    }

    /// A value of the wrong type, out of range or not one of the choices names its key.
    #[test]
    fn bad_values_name_their_key() {
        for (text, key) in [
            ("[recording]\nfps = 24\n", "recording.fps"),
            (
                "[recording]\nafter_stop = \"open\"\n",
                "recording.after_stop",
            ),
            ("[screenshots]\nmode = 3\n", "screenshots.mode"),
            (
                "[screenshots]\nnotification = \"toast\"\n",
                "screenshots.notification",
            ),
            (
                "[screenshots]\nselection_magnifier = 3\n",
                "screenshots.selection_magnifier",
            ),
            (
                "[screenshots]\nselection_magnifier = \"always\"\n",
                "screenshots.selection_magnifier",
            ),
            // A bare letter is no shortcut.
            ("[shortcuts]\nscreenshot = \"S\"\n", "shortcuts.screenshot"),
            // The eraser is never a start (a fresh capture has nothing to erase).
            (
                "[screenshots]\nstart_tool = \"eraser\"\n",
                "screenshots.start_tool",
            ),
            ("general = 1\n", "general"),
        ] {
            assert!(
                matches!(parse(text), Err(SettingsError::Invalid { key: k, .. }) if k == key),
                "{text:?}"
            );
        }
    }

    #[test]
    fn syntax_error_gives_the_line() {
        assert!(matches!(
            parse("[general]\ntray_icon = true\n= 5\n"),
            Err(SettingsError::Syntax { line: 3, .. })
        ));
    }

    /// The file format: each key is read by its name into its own field, and every key the
    /// file leaves out keeps its default (an older file has fewer keys).
    #[test]
    fn keys_are_read_by_their_names() {
        let s = parse(
            "[screenshots]\nmode = \"full-screen\"\nformat = \"jpg\"\npreview_seconds = 99\n\
             preview = false\npreview_errors = false\nnotification = \"card\"\nsound = false\n\
             copied_toast = false\nauto_copy_edits = false\npicker_copy_on_click = false\n\
             picker_copy_format = \"rgb\"\nmagnifier_slow_pointer = false\n\
             start_tool = \"pen\"\nlast_tool = \"shapes\"\npins = false\n\
             [shortcuts]\nextra_record = \"Ctrl+Alt+F10\"\ntake_text_key = false\n\
             take_window_key = false\n\
             text_extractor = \"Ctrl+Alt+T\"\ntake_picker_key = false\n\
             color_picker = \"Ctrl+Alt+C\"\npin_clipboard = \"Ctrl+Alt+V\"\n\
             take_pin_clipboard_key = true\n\
             [recording]\nfps = 30\nafter_stop = \"notify\"\nauto_save = false\n\
             [text]\nextractor_auto_copy = true\nextractor_remove_line_breaks = false\n\
             pen_hides_words = false\n\
             [general]\npaused = true\n",
        );
        let mut want = Settings::default();
        let w = &mut want.screenshots;
        w.mode = ModeName::FullScreen;
        w.format = ImageFormat::Jpg;
        // Clamped to 1..=30.
        w.preview_seconds = 30;
        w.preview = false;
        w.preview_errors = false;
        w.notification = Notification::Card;
        w.sound = false;
        w.copied_toast = false;
        w.auto_copy_edits = false;
        w.picker_copy_on_click = false;
        w.picker_copy_format = PickerCopyFormat::Rgb;
        w.magnifier_slow_pointer = false;
        w.start_tool = StartTool::Pen;
        w.last_tool = ToolName::Shapes;
        w.pins = false;
        want.shortcuts.extra_record = Some("Ctrl+Alt+F10".parse::<Shortcut>().unwrap());
        want.shortcuts.take_text_key = false;
        want.shortcuts.take_window_key = false;
        want.shortcuts.text_extractor = "Ctrl+Alt+T".parse::<Shortcut>().unwrap();
        want.shortcuts.take_picker_key = false;
        want.shortcuts.color_picker = "Ctrl+Alt+C".parse::<Shortcut>().unwrap();
        want.shortcuts.pin_clipboard = Some("Ctrl+Alt+V".parse::<Shortcut>().unwrap());
        want.shortcuts.take_pin_clipboard_key = true;
        want.recording.fps = 30;
        want.recording.after_stop = AfterStop::Notify;
        want.recording.auto_save = false;
        want.text.extractor_auto_copy = true;
        want.text.extractor_remove_line_breaks = false;
        want.text.pen_hides_words = false;
        want.general.paused = true;
        assert_eq!(s, Ok(want));
    }

    #[test]
    fn unified_overlay_and_magnetic_edges_round_trip_toml() {
        let mut s = Settings::default();
        s.screenshots.unified_overlay = true;
        s.screenshots.magnetic_edges = true;

        let text = to_toml(&s);
        assert!(text.contains("unified_overlay = true"), "{text}");
        assert!(text.contains("magnetic_edges = true"), "{text}");
        assert_eq!(parse(&text), Ok(s));

        // Partial file: setting one leaves the other at its default (false).
        let one = parse("[screenshots]\nunified_overlay = true\n").unwrap();
        assert!(one.screenshots.unified_overlay);
        assert!(!one.screenshots.magnetic_edges);

        let other = parse("[screenshots]\nmagnetic_edges = true\n").unwrap();
        assert!(!other.screenshots.unified_overlay);
        assert!(other.screenshots.magnetic_edges);
    }

    #[test]
    fn unknown_area_options_leave_the_mode_and_other_choices_intact() {
        let file = "[screenshots]\nmode = 'rectangle'\nfuture_area = true\nfuture_hint_shown = 2\nfuture_limit = 8000\nquick_markup = false";
        let result = read(file).unwrap();
        assert!(result.wrong.is_empty());
        let mut expected = Settings::default();
        expected.screenshots.quick_markup = false;
        assert_eq!(result.settings, expected);
        assert_eq!(parse(file).unwrap(), expected);
        assert!(!to_toml(&expected).contains("future_"));
    }

    #[test]
    fn rectangle_zones_defaults_to_parts_round_trips_and_reads_unknown_words_as_default() {
        assert_eq!(
            Settings::default().screenshots.rectangle_zones,
            RectangleZones::Parts
        );
        for zones in [
            RectangleZones::Parts,
            RectangleZones::Windows,
            RectangleZones::Off,
        ] {
            let mut s = Settings::default();
            s.screenshots.rectangle_zones = zones;
            let text = to_toml(&s);
            assert!(
                text.contains(&format!("rectangle_zones = \"{}\"", zones.as_str())),
                "{text}"
            );
            assert_eq!(parse(&text), Ok(s));
        }
        let unknown = parse("[screenshots]\nrectangle_zones = \"elements\"\n").unwrap();
        assert_eq!(unknown.screenshots.rectangle_zones, RectangleZones::Parts);
    }

    #[test]
    fn zones_light_defaults_to_settled_round_trips_and_reads_unknown_words_as_default() {
        assert_eq!(
            Settings::default().screenshots.zones_light,
            ZonesLight::Settled
        );
        for light in [ZonesLight::Settled, ZonesLight::Always] {
            let mut s = Settings::default();
            s.screenshots.zones_light = light;
            let text = to_toml(&s);
            assert!(
                text.contains(&format!("zones_light = \"{}\"", light.as_str())),
                "{text}"
            );
            assert_eq!(parse(&text), Ok(s));
        }
        let unknown = parse("[screenshots]\nzones_light = \"dwell\"\n").unwrap();
        assert_eq!(unknown.screenshots.zones_light, ZonesLight::Settled);
    }
}

#[cfg(test)]
mod read_tests {
    use super::*;

    #[test]
    fn windows_switches_open_with_requires_opt_in() {
        let defaults = to_toml(&Settings::default());
        assert!(defaults.contains("open_with = false"));
        let current = parse("[general]\nopen_with = true").unwrap();
        assert!(to_toml(&current).contains("open_with = true"));
        let bad = read("[general]\nopen_with = 4\npaused = true").unwrap();
        assert_eq!(bad.wrong, ["general.open_with"]);
        assert!(to_toml(&bad.settings).contains("open_with = false"));
        let live = bad.keeping(&current);
        assert!(live.general.paused);
        assert!(to_toml(&live).contains("open_with = false"));
    }

    #[test]
    fn keeping_a_clean_reading_keeps_every_choice() {
        let reading = read(
            "[screenshots]\npreview_seconds = 40\npointer = true\n\
             [shortcuts]\nrecord = \"ctrl+r\"\nextra_record = \"F9\"\npin_clipboard = \"Alt+0\"\n",
        )
        .unwrap();
        assert!(reading.wrong.is_empty());
        let expected = reading.settings.clone();
        assert_eq!(expected.screenshots.preview_seconds, 30);
        assert_eq!(expected.shortcuts.record.key, Key::Letter('R'));
        assert_eq!(reading.keeping(&Settings::default()), expected);
    }

    #[test]
    fn keeping_a_handwritten_reading_still_normalizes_it() {
        let current = Settings::default();
        for (requested, expected) in [(0, 1), (31, 30)] {
            let mut settings = current.clone();
            settings.screenshots.preview_seconds = requested;
            let kept = Reading::from(settings).keeping(&current);
            assert_eq!(kept.screenshots.preview_seconds, expected);
        }

        let mut reading = read("").unwrap();
        let mut shortcut = reading.settings.shortcuts.record;
        shortcut.key = Key::Letter('r');
        reading.settings.shortcuts.extra_record = Some(shortcut);
        let kept = reading.keeping(&current);
        assert_eq!(kept.shortcuts.extra_record, Some(current.shortcuts.record));
    }

    /// Only the word itself allows going online, and an older file has not been asked.
    #[test]
    fn online_is_on_for_the_word_on_alone() {
        let online = |line: &str| {
            let r = read(&format!("[general]\npaused = true\n{line}\n")).unwrap();
            assert!(r.wrong.is_empty() && r.settings.general.paused, "{line}");
            r.settings.general.online
        };
        assert_eq!(online(""), Online::Ask);
        assert_eq!(online("online = \"ask\""), Online::Ask);
        assert_eq!(online("online = \"on\""), Online::On);
        for other in [
            "\"off\"",
            "\"On\"",
            "\"weekly\"",
            "\"\"",
            "true",
            "1",
            "1.5",
            "[\"on\"]",
            "{ on = true }",
            "2026-12-27",
        ] {
            assert_eq!(online(&format!("online = {other}")), Online::Off, "{other}");
        }
    }

    const WRONG: &str = "text = 3\n[general]\npaused = true\ntray_icon = \"yes\"\n\
         [screenshots]\nauto_save = false\nmode = \"triangle\"\n\
         [recording]\nauto_save = false\nfps = 50\n";

    /// Wrong values cost only themselves: every other value of the file counts, and the
    /// wrong keys are named, never what they hold.
    #[test]
    fn a_wrong_value_takes_its_default_and_no_other() {
        let r = read(WRONG).unwrap_or_default();
        assert_eq!(r.says, parse_toml(WRONG).unwrap());
        let mut names = r.wrong.clone();
        names.sort();
        assert_eq!(
            names,
            [
                "general.tray_icon",
                "recording.fps",
                "screenshots.mode",
                "text"
            ]
        );
        let mut want = Settings::default();
        want.general.paused = true;
        want.screenshots.auto_save = false;
        want.screenshots.mode = ModeName::Rectangle;
        want.recording.auto_save = false;
        assert_eq!(r.settings, want);

        // While Facet runs, the wrong ones keep what is in use.
        let mut now = Settings::default();
        now.general.tray_icon = !now.general.tray_icon;
        now.screenshots.mode = ModeName::Freeform;
        now.recording.fps = 30;
        now.text.enabled = !now.text.enabled;
        let kept = r.keeping(&now);
        now.general.paused = true;
        now.screenshots.auto_save = false;
        now.recording.auto_save = false;
        assert_eq!(kept, now);
    }

    #[test]
    fn a_good_file_reads_as_before_and_a_broken_one_not_at_all() {
        let good = "[recording]\nfps = 30\n";
        let r = read(good).expect("reads");
        assert_eq!(r.says, parse_toml(good).unwrap());
        assert_eq!((Ok(r.settings), r.wrong), (parse(good), Vec::new()));
        assert!(matches!(
            read("[recording]\nfps = "),
            Err(SettingsError::Syntax { .. })
        ));
    }
}

#[cfg(test)]
mod first_run_tests {
    use super::*;

    /// Every row of the decision table.
    #[test]
    fn first_run_reads_the_file_as_it_was_at_start() {
        // No file: a fresh install, unless an earlier run left its logs folder.
        assert_eq!(first_run(None, false), FirstRun::NoFile);
        assert_eq!(first_run(None, true), FirstRun::ExistingInstall);
        // The user's own file: no [general] at all.
        let theirs = "[screenshots]\nauto_save = false\n";
        assert_eq!(first_run(Some(theirs), false), FirstRun::ExistingInstall);
        assert_eq!(
            first_run(
                Some("# mine\r\n[screenshots]\r\nauto_save = false\r\n"),
                true
            ),
            FirstRun::ExistingInstall
        );
        // [general] without the key, and an empty file.
        assert_eq!(
            first_run(Some("[general]\ntray_icon = true\n"), false),
            FirstRun::ExistingInstall
        );
        assert_eq!(first_run(Some(""), false), FirstRun::ExistingInstall);
        // The key, either way; the logs folder changes nothing once the file says so.
        let not_done = "[general]\nfirst_run_done = false\n";
        assert_eq!(first_run(Some(not_done), false), FirstRun::NotDone);
        assert_eq!(first_run(Some(not_done), true), FirstRun::NotDone);
        let done = "[general]\nfirst_run_done = true\n";
        assert_eq!(first_run(Some(done), false), FirstRun::Done);
        // Text that does not parse, or a wrong value: never read as not done. A wrong value
        // elsewhere takes nothing from the key.
        assert_eq!(
            first_run(Some("= broken"), false),
            FirstRun::ExistingInstall
        );
        assert_eq!(
            first_run(
                Some("[general]\nfirst_run_done = false\n[recording]\nfps = \"24\"\n"),
                false
            ),
            FirstRun::NotDone
        );
        assert_eq!(
            first_run(Some("[general]\nfirst_run_done = \"no\"\n"), false),
            FirstRun::ExistingInstall
        );
    }

    /// Adding the key to an existing install's file keeps every other byte.
    #[test]
    fn the_key_is_added_after_everything_else() {
        let theirs = "# my settings\n[screenshots]\nauto_save = false # off\n";
        let out = set_value(theirs, "general", "first_run_done", "true");
        assert_eq!(out, format!("{theirs}\n[general]\nfirst_run_done = true\n"));
        assert_eq!(first_run(Some(&out), false), FirstRun::Done);
    }

    /// A file saved with a byte order mark, its first line a section header: the key goes
    /// into that section, not into a second one of the same name, and can be removed again.
    #[test]
    fn a_byte_order_mark_does_not_hide_the_first_header() {
        let text = "\u{FEFF}[general]\r\ntray_icon = true\r\n";
        let out = set_value(text, "general", "first_run_done", "true");
        assert_eq!(
            out,
            "\u{FEFF}[general]\r\ntray_icon = true\r\nfirst_run_done = true\r\n"
        );
        assert_eq!(remove_value(&out, "general", "first_run_done"), text);
    }
}

#[cfg(test)]
mod picker_tests {
    use super::*;

    #[test]
    fn selection_magnifier_writes_its_name_and_preserves_the_hint_counter() {
        // Ctrl by default.
        let d = Settings::default().screenshots;
        assert_eq!(d.selection_magnifier, MagnifierMode::Ctrl);
        // Written as its name, never as a bool.
        let mut s = Settings::default();
        s.screenshots.selection_magnifier = MagnifierMode::Auto;
        s.screenshots.magnifier_hint_shown = 2;
        let text = to_toml(&s);
        assert!(text.contains("selection_magnifier = \"auto\""), "{text}");
        // The hint counter: 0 by default, read back as written.
        assert_eq!(d.magnifier_hint_shown, 0);
        assert_eq!(parse(&text), Ok(s));
    }

    #[test]
    fn set_value_rewrites_adds_or_appends_and_keeps_the_rest() {
        let text = "# mine\r\n[screenshots]\r\nsound = false # quiet\r\npicker_copy_on_click = false\r\n\r\n[text]\r\nenabled = true\r\n";
        let out = set_value(text, "screenshots", "picker_copy_on_click", "true");
        assert_eq!(
            out,
            text.replace(
                "picker_copy_on_click = false",
                "picker_copy_on_click = true"
            )
        );
        // Not there yet: added at the end of its section, before the blank line.
        let text = "[screenshots]\nsound = false\n\n[text]\nenabled = true\n";
        let out = set_value(text, "screenshots", "picker_copy_on_click", "true");
        assert_eq!(
            out,
            "[screenshots]\nsound = false\npicker_copy_on_click = true\n\n[text]\nenabled = true\n"
        );
        // No section: added at the end.
        let out = set_value(
            "[text]\nenabled = true\n",
            "screenshots",
            "picker_copy_on_click",
            "true",
        );
        assert_eq!(
            out,
            "[text]\nenabled = true\n\n[screenshots]\npicker_copy_on_click = true\n"
        );
        assert_eq!(
            set_value("", "screenshots", "picker_copy_on_click", "false"),
            "[screenshots]\npicker_copy_on_click = false\n"
        );
        // A key whose name starts the same is another key.
        let out = set_value(
            "[screenshots]\npicker_copy_on_click_x = 1\n",
            "screenshots",
            "picker_copy_on_click",
            "true",
        );
        assert!(out.contains("picker_copy_on_click_x = 1\npicker_copy_on_click = true"));
    }

    /// Headers written `[ name ]` or followed by a comment, and quoted keys, are the same
    /// section and key (valid TOML): the value is rewritten in place, not added in a second
    /// section the parser would then refuse.
    #[test]
    fn spaced_or_commented_headers_and_quoted_keys_are_found() {
        for text in [
            "[screenshots] # mine\nmode = \"rectangle\"\n",
            "[ screenshots ]\nmode = \"rectangle\"\n",
            "[\"screenshots\"]\nmode = \"rectangle\"\n",
            "[screenshots]\n\"mode\" = \"rectangle\"\n",
            "[screenshots]\n'mode' = \"rectangle\"\n",
        ] {
            let out = set_value(text, "screenshots", "mode", "\"window\"");
            let s = parse(&out).unwrap_or_else(|e| panic!("{text:?} -> {out:?}: {e}"));
            assert_eq!(s.screenshots.mode, crate::ModeName::Window, "{text:?}");
            assert_eq!(out.lines().count(), 2, "{text:?} -> {out:?}");
            assert_eq!(
                remove_value(&out, "screenshots", "mode").lines().count(),
                1,
                "{text:?}"
            );
        }
        // A quoted key is matched whole, not by its start.
        let out = set_value(
            "[screenshots]\n\"mode_x\" = 1\n",
            "screenshots",
            "mode",
            "\"window\"",
        );
        assert_eq!(out, "[screenshots]\n\"mode_x\" = 1\nmode = \"window\"\n");
    }

    /// A key line's own comment stays when its value is replaced; a `#` inside a quoted
    /// value is not a comment.
    #[test]
    fn a_replaced_value_keeps_its_line_comment() {
        let cases = [
            (
                "auto_save = false # off at work",
                "true",
                "auto_save = true # off at work",
            ),
            (
                r#"folder = "D:\\a#b"   # mine"#,
                r#""E:\\c""#,
                r#"folder = "E:\\c"   # mine"#,
            ),
            (r"folder = 'D:\a#b'", r"'E:\c'", r"folder = 'E:\c'"),
            (r##"folder = "a\"#b"#c"##, r#""x""#, r#"folder = "x" #c"#),
        ];
        for (before, value, after) in cases {
            let key = before.split(' ').next().unwrap_or_default();
            let out = set_value(
                &format!("[screenshots]\n{before}\n"),
                "screenshots",
                key,
                value,
            );
            assert_eq!(out, format!("[screenshots]\n{after}\n"), "{before}");
        }
    }

    /// The writer puts a folder holding both `'` and `\` in triple quotes; a `#` inside
    /// them, or a quote just before the closing ones, is still the value, not a comment.
    #[test]
    fn a_hash_inside_triple_quotes_is_not_a_comment() {
        let cases = [
            (r"folder = '''it's C# \x'''", r"folder = 'E:\c'"),
            (r"folder = '''a#''''' # mine", r"folder = 'E:\c' # mine"),
            (
                r##"folder = """a"#\"""b""" # mine"##,
                r"folder = 'E:\c' # mine",
            ),
        ];
        for (before, after) in cases {
            let out = set_value(
                &format!("[screenshots]\n{before}\n"),
                "screenshots",
                "folder",
                r"'E:\c'",
            );
            assert_eq!(out, format!("[screenshots]\n{after}\n"), "{before}");
            let parsed: toml::Table = toml::from_str(&out).unwrap();
            assert_eq!(parsed["screenshots"]["folder"].as_str(), Some(r"E:\c"));
        }
    }
}
