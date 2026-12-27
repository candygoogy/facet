//! The capture bar at the top of the overlay, with the mode drop-down.
//!
//! Tooltips and labels are Snipping Tool's own strings. Icons
//! are code points of Segoe Fluent Icons, from Microsoft's list at
//! <https://learn.microsoft.com/en-us/windows/apps/design/iconography/segoe-fluent-icons-font>.
//! Segoe MDL2 Assets, the fallback, has the same code points.

use std::sync::Arc;

use snip_geometry::design::menu::COMMAND_WIDTH;
use snip_geometry::{Mode, Monitor, Rect, dip_to_px};

use super::layout::{BUTTON_DIP, Group, MENU_WIDTH_DIP, menu, menu_at, place_toolbar, row};
use super::magnifier::ColorFormat;
use super::{Bar, CaptionCommand, Control, ControlId, ControlState, Menu, TextMenuItem, ToolKeys};

/// Space between the top of the monitor and the bar, in DIPs.
// TODO(F7 observe): "Bar position, look and animation": the default.
const TOP_DIP: f32 = 16.0;
/// Width of the mode drop-down button (icon and chevron), in DIPs.
pub(crate) const DROPDOWN_DIP: f32 = 56.0;
/// Width of the non-interactive red-dot "Record" badge shown on the capture bar when
/// Win+Shift+R opens instant-record mode in combined capture mode, in DIPs.
const INSTANT_RECORD_BADGE_DIP: f32 = 90.0;
/// The chevron on the drop-down button: ChevronDown.
pub(crate) const CHEVRON: char = '\u{E70D}';

/// The tooltip (for a menu item, the label) and icon of a control.
fn face(id: ControlId) -> (&'static str, char) {
    match id {
        // `snippingModeDropdown/ToolTipService/ToolTip` says "Snipping area"; Facet says
        // screenshot everywhere. The icon is the current mode's.
        ControlId::ModeMenu => ("Screenshot area", '\u{F407}'),
        // `snippingModeRectangleDropDownOption/Text`; RectangularClipping.
        ControlId::ModeRectangle => ("Rectangle", '\u{F407}'),
        // `snippingModeWindowDropDownOption/Text`; WindowSnipping.
        ControlId::ModeWindow => ("Window", '\u{F7ED}'),
        // `snippingModeFullscreenDropDownOption/Text`; FullScreen.
        ControlId::ModeFullScreen => ("Full screen", '\u{E740}'),
        // `snippingModeFreeformDropDownOption/Text`; FreeFormClipping.
        ControlId::ModeFreeform => ("Freeform", '\u{F408}'),
        #[cfg(feature = "scrolling")]
        // Facet's own (Snipping Tool has no scrolling capture); ScrollUpDown.
        ControlId::ModeScrolling => ("Scrolling", '\u{EC8F}'),
        // `SnipLabel` says "Snip"; Facet says screenshot everywhere. Camera.
        ControlId::Photo => ("Screenshot", '\u{E722}'),
        // `RecordLabel`; Video.
        ControlId::Video => ("Record", '\u{E714}'),
        // `LiveAnnotationModeToolTip`; Edit.
        ControlId::QuickMarkup => ("Quick mark-up (Ctrl + E)", '\u{E70F}'),
        // `CloseScreenshotOverlayToolbarTooltip`; Cancel.
        ControlId::Close => ("Close (Esc)", '\u{E711}'),
        // `CopyButton/ToolTipService/ToolTip`; Copy.
        ControlId::Copy => ("Copy (Ctrl + C)", '\u{E8C8}'),
        // `SaveButton/ToolTipService/ToolTip`; Save.
        ControlId::Save => ("Save as (Ctrl + S)", '\u{E74E}'),
        // `DeleteButton/ToolTipService/ToolTip`; Delete.
        ControlId::Discard => ("Discard screenshot (Esc)", '\u{E74D}'),
        // Facet's own (Snipping Tool has no pin); Pin.
        ControlId::Pin => ("Pin to screen (Ctrl + T)", '\u{E718}'),
        // `SelectButton/ToolTipService/ToolTip`; TouchPointer (the font has no arrow cursor).
        ControlId::Select => ("Select (Ctrl + W)", '\u{E7C9}'),
        // TODO(F7 observe): pen, highlighter and eraser have no string in the sheet.
        ControlId::Pen => ("Ballpoint pen", '\u{E76D}'),
        ControlId::Highlighter => ("Highlighter", '\u{E7E6}'),
        ControlId::Eraser => ("Eraser", '\u{E75C}'),
        // `EraseAllMarkups`.
        ControlId::EraseAll => ("Erase all mark-ups", '\u{ED62}'),
        // The font has no Shapes icon: the painter draws one (a square and a circle).
        ControlId::Shapes => ("Shapes", '\u{0}'),
        ControlId::Format(cmd) => cmd.face(),
        ControlId::AddText => ("Add text", 'T'),
        ControlId::ShapeRectangle => ("Square", '\u{E739}'),
        ControlId::ShapeOval => ("Oval", '\u{EA3A}'),
        // Drawn by the painter: E738 turned 45°.
        ControlId::ShapeLine => ("Straight line", '\u{0}'),
        ControlId::ShapeArrow => ("Arrow", '\u{E8AD}'),
        ControlId::OutlineColor => ("Outline", '\u{0}'),
        ControlId::FillColor => ("Fill", '\u{0}'),
        ControlId::Crop => ("Image crop", '\u{E7A8}'),
        // Accept, as the copy buttons' check (CheckMark is a check box's, a third smaller).
        ControlId::CropApply => ("Apply (Enter)", '\u{E8FB}'),
        ControlId::CropCancel => ("Cancel (Esc)", '\u{E711}'),
        ControlId::ColorPick => ("Colour picker", '\u{EF3C}'),
        ControlId::Undo => ("Undo (Ctrl + Z)", '\u{E7A7}'),
        ControlId::Redo => ("Redo (Ctrl + Y)", '\u{E7A6}'),
        ControlId::SaveAs => ("Save as (Ctrl + S)", '\u{E792}'),
        ControlId::Zoom => ("Zoom", '\u{E71E}'),
        ControlId::ZoomIn => ("Zoom in", '\u{E8A3}'),
        ControlId::ZoomOut => ("Zoom out", '\u{E71F}'),
        ControlId::ZoomFit => ("Fit to window", '\u{E9A6}'),
        ControlId::ZoomActual => ("100%", '\u{E71E}'),
        // Painted as the zoom flyout's slider (its ends say "Best fit" and "Maximum zoom").
        ControlId::ZoomLevel => ("Zoom", '\u{0}'),
        ControlId::More => ("More", '\u{E712}'),
        ControlId::MoreSave => ("Save", '\u{E74E}'),
        ControlId::MorePin => ("Pin to screen", '\u{E718}'),
        ControlId::MoreFolder => ("Open screenshots folder", '\u{E838}'),
        ControlId::MoreSettings => ("Settings", '\u{E713}'),
        ControlId::Swatch(i) => (super::toolbar::swatch_name(i), '\u{0}'),
        ControlId::Thickness => ("Thickness", '\u{0}'),
        // `BlurButtonTooltip`; PortraitBlur.
        ControlId::Blur => ("Blur (Ctrl + U)", '\u{EABE}'),
        // TODO(F7 observe): the two looks have no strings in the sheet. PortraitBlur and
        // GridViewSmall (small squares: blocks).
        ControlId::BlurLookBlur => ("Blur", '\u{EABE}'),
        ControlId::BlurLookPixelate => ("Pixelate", '\u{F232}'),
        // snip's own look; CheckboxFill, a solid square.
        ControlId::BlurLookBlackBox => ("Black box", '\u{E73B}'),
        // The flyout's slider, as Snipping Tool names it.
        ControlId::BlurStrength => ("Blur intensity", '\u{0}'),
        // `AuxiliaryToolbarDropdownButtonAutomationName`; GridView, with a chevron.
        ControlId::MoreTools => ("More tools", '\u{F0E2}'),
        // `ColorPickerAuxMode/Label`; Eyedropper.
        ControlId::ToolColorPicker => ("Colour picker", '\u{EF3C}'),
        // `OverlayTextExtractorButton`; TextSelect, as Scan text.
        ControlId::ToolTextExtractor => ("Text extractor", '\u{F683}'),
        // `Overlay/BackButton/ToolTipService/ToolTip`; Back.
        ControlId::Back => ("Back to main screen capture controls", '\u{E72B}'),
        // `ColorPicker/FormatDropdown/ToolTip`; the button shows the format's name.
        ControlId::ColorFormat => ("Default colour format", '\u{0}'),
        // `ColorFormat/HEX/Name`, `ColorFormat/RGB/Name`.
        ControlId::FormatHex => ("HEX", '\u{0}'),
        ControlId::FormatRgb => ("RGB", '\u{0}'),
        // TODO(F7 observe): the value has no tooltip in the sheet; a click copies it.
        ControlId::HexValue | ControlId::RgbValue => ("Copy", '\u{0}'),
        // snip's own: no Snipping Tool counterpart. Click, an arrow pointer: Copy's glyph
        // is on the value beside it, and TouchPointer is Select's.
        ControlId::CopyOnClick => ("Copy on click", '\u{E8B0}'),
        // The editor's right-click menu (`CopyMenuItem/Text`,
        // `SaveMenuItem/Text`, `DeleteMenuItem/Text`, `UndoMenuItemText`,
        // `RedoMenuItemText`); the toolbar's glyphs.
        ControlId::MenuCopy => ("Copy", '\u{E8C8}'),
        ControlId::MenuSaveAs => ("Save as", '\u{E792}'),
        ControlId::MenuDelete => ("Delete", '\u{E74D}'),
        ControlId::MenuUndo => ("Undo", '\u{E7A7}'),
        ControlId::MenuRedo => ("Redo", '\u{E7A6}'),
        ControlId::CaptionCommand(command) => match command {
            CaptionCommand::Undo => ("Undo", '\u{E7A7}'),
            CaptionCommand::Redo => ("Redo", '\u{E7A6}'),
            CaptionCommand::Cut => ("Cut", '\u{E8C6}'),
            CaptionCommand::Copy => ("Copy", '\u{E8C8}'),
            CaptionCommand::Paste => ("Paste", '\u{E77F}'),
            CaptionCommand::SelectAll => ("Select all", '\u{E8B3}'),
            CaptionCommand::ClearFormatting => ("Clear formatting", '\u{E75C}'),
            CaptionCommand::Edit => ("Edit text", '\u{E70F}'),
            CaptionCommand::Duplicate => ("Duplicate", '\u{E8C8}'),
            CaptionCommand::Forward => ("Bring forward", '\u{E74A}'),
            CaptionCommand::Backward => ("Send backward", '\u{E74B}'),
            CaptionCommand::ResetRotation => ("Reset rotation", '\u{E72C}'),
            CaptionCommand::Delete => ("Delete", '\u{E74D}'),
        },
        // Text actions. `OcrOverlayButtonTooltip`; TextSelect.
        ControlId::ScanText => ("Scan text", '\u{F683}'),
        // `CopyAllTextButton/ToolTipService/ToolTip`; SelectAll (all of it), beside Copy for the selection.
        ControlId::CopyAllText => ("Copy all text in the selected area", '\u{E8B3}'),
        // `CopySelectedTextToolTip`; Copy.
        ControlId::CopySelectedText => ("Copy selected text (Ctrl + C)", '\u{E8C8}'),
        // The Text extractor's switches, Snipping Tool's labels. TODO(observe):
        // their icons; Copy, and ReturnKey for the line breaks.
        ControlId::ExtractorAutoCopy => ("Automatically copy text", '\u{E8C8}'),
        ControlId::ExtractorRemoveLineBreaks => ("Remove line breaks", '\u{E751}'),
        // `OcrQuickRedactLabel`; Hide (an eye struck through).
        ControlId::QuickRedact => ("Quick redact", '\u{ED1A}'),
        // `OcrQuickRedactOptionsText`; ChevronDown.
        ControlId::RedactOptions => ("Quick redact options", CHEVRON),
        // `OcrRedactEMailAddressesText`, `OcrRedactPhoneNumbersText`; Mail, Phone.
        ControlId::RedactEmails => ("Email addresses", '\u{E715}'),
        ControlId::RedactPhones => ("Phone numbers", '\u{E717}'),
        // `OcrRedactRemoveRedationsText`; ClearAllInk, as Erase all mark-ups.
        ControlId::RemoveAllRedactions => ("Remove all redactions", '\u{ED62}'),
        // A link's (table 7); [`super::qr_chip`] sets each chip's own from its kind.
        ControlId::QrPrimary(_) => ("Open link", '\u{E71B}'),
        ControlId::QrCopy(_) => ("Copy link", '\u{E8C8}'),
        // `OcrCopyText`, `OcrSelectAll`, `OcrRedactText`, `OcrUnredactText`; Copy,
        // SelectAll, Hide, and View (the eye open again).
        ControlId::TextMenu(item) => match item {
            TextMenuItem::CopyText => ("Copy text", '\u{E8C8}'),
            TextMenuItem::SelectAll => ("Select all", '\u{E8B3}'),
            TextMenuItem::RedactText => ("Redact text", '\u{ED1A}'),
            TextMenuItem::RemoveRedaction => ("Remove redaction", '\u{E890}'),
        },
        // Combined capture mode: starts recording the standing selection. Record glyph
        // (matching `RecStart`), labelled "Record" ([`RECORD_LABEL`]).
        ControlId::RecordSelection => ("Start recording", '\u{E7C8}'),
        // Recording. `StartRecordingButtonToolTip`; Record. The
        // button's own label, "Start" (`StartLabel`), is [`START_LABEL`].
        ControlId::RecStart => ("Start recording", '\u{E7C8}'),
        // Not buttons: the elapsed time, painted by `paint_record_bar`, and the zone's
        // size on the Start bar.
        ControlId::RecTime | ControlId::RecZoneSize(_) => ("", '\u{0}'),
        // Combined capture mode instant-record badge on the capture bar (not a button).
        ControlId::InstantRecordBadge => ("Select an area to record immediately", '\u{0}'),
        // `PauseRecordingButtonLabel`; Pause. `record_bar` gives the paused face.
        ControlId::RecPause => ("Pause recording", PAUSE_GLYPH),
        // `StopRecordingButtonToolTip`; StopSolid. An accent button as Start, its label
        // "Stop" (`record_bar::STOP_LABEL`).
        ControlId::RecStop => ("Stop recording", '\u{EE95}'),
        // `DiscardRecordingButtonToolTip`; Delete, as Discard screenshot.
        ControlId::RecDiscard => ("Discard recording", '\u{E74D}'),
        // The scroll bar's height slot is not a button. Done uses the CheckMark glyph.
        #[cfg(feature = "scrolling")]
        ControlId::ScrollHeight => ("", '\u{0}'),
        #[cfg(feature = "scrolling")]
        ControlId::ScrollDone => ("Done (Enter)", '\u{E73E}'),
        // `UnmutedSystemAudioButtonLabel`; Volume. `record_bar` gives the muted face.
        ControlId::RecSystemSound => ("Mute system audio", '\u{E767}'),
        // `MutedMicrophoneButtonLabel`; the microphone struck through. `record_bar` gives
        // the other faces.
        ControlId::RecMicrophone => ("Unmute microphone", '\u{F781}'),
        // The clip window's controls.
        ControlId::ClipTimeline
        | ControlId::ClipPlay
        | ControlId::ClipMute
        | ControlId::ClipVolume
        | ControlId::ClipTrim
        | ControlId::ClipGif
        | ControlId::ClipCopy
        | ControlId::ClipSaveAs
        | ControlId::ClipFolder
        | ControlId::ClipDelete
        | ControlId::TrimApply
        | ControlId::TrimCancel
        | ControlId::TrimStart
        | ControlId::TrimEnd
        | ControlId::GifHigh
        | ControlId::GifLow
        | ControlId::GifWidth(_)
        | ControlId::GifCopy
        | ControlId::GifExport
        | ControlId::GifContinue
        | ControlId::GifCancel
        | ControlId::DialogPrimary
        | ControlId::DialogSecondary
        | ControlId::DialogClose => super::clip_bar::clip_face(id),
    }
}

/// The keys of menu item `id`, one keycap each, shown at the right of its row: the editor's
/// "..." and right-click menus and the text menu, as the tray menu shows its own. Empty
/// for an item without a key. Only keys that do the item's work where its menu opens.
pub fn menu_keys(id: ControlId) -> &'static [&'static str] {
    match id {
        ControlId::CaptionCommand(CaptionCommand::Cut) => &["Ctrl", "X"],
        ControlId::CaptionCommand(CaptionCommand::Paste) => &["Ctrl", "V"],
        ControlId::MenuCopy
        | ControlId::CaptionCommand(CaptionCommand::Copy)
        | ControlId::TextMenu(TextMenuItem::CopyText) => &["Ctrl", "C"],
        ControlId::MenuSaveAs => &["Ctrl", "S"],
        ControlId::MenuUndo | ControlId::CaptionCommand(CaptionCommand::Undo) => &["Ctrl", "Z"],
        ControlId::MenuRedo | ControlId::CaptionCommand(CaptionCommand::Redo) => &["Ctrl", "Y"],
        ControlId::MorePin => &["Ctrl", "T"],
        ControlId::CaptionCommand(CaptionCommand::SelectAll)
        | ControlId::TextMenu(TextMenuItem::SelectAll) => &["Ctrl", "A"],
        _ => &[],
    }
}

/// Pause, on the record bar while recording.
pub(crate) const PAUSE_GLYPH: char = '\u{E769}';
/// The label on the Start button (`StartLabel`); its tooltip is the control's.
pub(crate) const START_LABEL: &str = "Start";
/// The label on the standing overlay toolbar's Record button in combined capture mode.
pub(crate) const RECORD_LABEL: &str = "Record";
/// The mode drop-down's tooltip on the video side (`RecordingModeDropdown` tooltip).
const RECORDING_AREA: &str = "Recording area";
/// Close's tooltip on the video side and on the Start bar
/// (`CancelRecordingButtonToolTip`).
pub(crate) const CANCEL_RECORDING: &str = "Cancel recording (Esc)";

/// A control of `id` in `state`, with its tooltip and icon.
pub(crate) fn new_control(id: ControlId, state: ControlState) -> Control {
    control(id, state)
}

fn control(id: ControlId, state: ControlState) -> Control {
    let (tooltip, icon) = face(id);
    Control {
        id,
        rect: Default::default(),
        state,
        tooltip,
        icon,
        copied: false,
    }
}

fn checked_if(on: bool) -> ControlState {
    if on {
        ControlState::Checked
    } else {
        ControlState::Normal
    }
}

/// The capture bar for `monitor`, centred horizontally 16 DIPs below its top edge, with
/// its mode menu closed.
///
/// Groups, split by dividers: the mode drop-down; the photo and video switch (only with
/// `video_available`); Quick markup and, with `text_available`, Text extractor; More tools;
/// Close. The menu lists the four modes with `mode` checked, and Scrolling before Freeform
/// ([`Bar::set_scrolling`]). Quick markup is checked when
/// on, and the selected side of the switch is checked. While video is selected, Freeform
/// and Scrolling are disabled and Quick markup, Text extractor and More tools leave the bar, which closes up:
/// recording has none of them; the drop-down's tooltip is "Recording area" and Close's
/// "Cancel recording (Esc)".
pub fn capture_bar(
    monitor: &Monitor,
    mode: Mode,
    quick_markup: bool,
    video_available: bool,
    video_selected: bool,
    text_available: bool,
) -> Bar {
    let video = video_selected;
    let normal_or_disabled = |id| {
        let photo_only = id == ControlId::ModeFreeform;
        #[cfg(feature = "scrolling")]
        let photo_only = photo_only || id == ControlId::ModeScrolling;
        if video && photo_only {
            ControlState::Disabled
        } else {
            ControlState::Normal
        }
    };
    // TODO(F7 observe): mode order and menu look: the spec's order, a WinUI menu.
    let items = [
        ControlId::ModeRectangle,
        ControlId::ModeWindow,
        ControlId::ModeFullScreen,
        #[cfg(feature = "scrolling")]
        ControlId::ModeScrolling,
        ControlId::ModeFreeform,
    ]
    .map(|id| control(id, normal_or_disabled(id)))
    .to_vec();

    let group = |controls| Group {
        controls,
        track: false,
    };
    let switch = Group {
        controls: if video_available {
            vec![
                (control(ControlId::Photo, checked_if(!video)), BUTTON_DIP),
                (control(ControlId::Video, checked_if(video)), BUTTON_DIP),
            ]
        } else {
            Vec::new()
        },
        track: true,
    };
    let tools = group(if video {
        Vec::new()
    } else {
        let mut buttons = vec![(
            control(ControlId::QuickMarkup, checked_if(quick_markup)),
            BUTTON_DIP,
        )];
        if text_available {
            buttons.push((
                control(ControlId::ToolTextExtractor, ControlState::Normal),
                BUTTON_DIP,
            ));
        }
        buttons
    });
    // The colour picker is reached through More tools, as in Snipping Tool; not
    // while video is selected (recording has no colour picker).
    let more = group(if video {
        Vec::new()
    } else {
        vec![(
            control(ControlId::MoreTools, ControlState::Normal),
            DROPDOWN_DIP,
        )]
    });
    let mut close = control(ControlId::Close, ControlState::Normal);
    let mut mode_menu = control(ControlId::ModeMenu, ControlState::Normal);
    if video {
        close.tooltip = CANCEL_RECORDING;
        mode_menu.tooltip = RECORDING_AREA;
    }
    let badge = group(if video && !video_available {
        vec![(
            control(ControlId::InstantRecordBadge, ControlState::Disabled),
            INSTANT_RECORD_BADGE_DIP,
        )]
    } else {
        Vec::new()
    });
    let dropdown = group(vec![(mode_menu, DROPDOWN_DIP)]);
    let close = group(vec![(close, BUTTON_DIP)]);

    let b = monitor.bounds;
    let scale = monitor.scale_percent;
    let centre_x = b.left + (b.right - b.left) / 2;
    let top = b.top + dip_to_px(TOP_DIP, scale);
    let (rect, controls) = row(
        vec![badge, dropdown, switch, tools, more, close],
        scale,
        centre_x,
        top,
    );
    let more_menu = controls
        .iter()
        .find(|c| c.id == ControlId::MoreTools)
        .map(|button| more_tools_menu(button.rect, rect, b, scale, None));
    let mut bar = Bar {
        rect,
        menu: menu(items, rect, scale),
        menu_aside: more_menu,
        controls,
        scale_percent: scale,
        mode,
        ink: Vec::new(),
        tool_keys: None,
    };
    bar.set_mode(mode);
    bar
}

impl Bar {
    /// This capture bar, just laid out on `monitor`, showing `keys` with its tools: the Text
    /// extractor's in its tooltip, the colour picker's in the More tools menu.
    #[must_use]
    pub fn with_tool_keys(mut self, keys: &Arc<ToolKeys>, monitor: &Monitor) -> Bar {
        if let Some(aside) = &mut self.menu_aside
            && let Some(button) = self.controls.iter().find(|c| c.id == aside.button)
        {
            *aside = more_tools_menu(
                button.rect,
                self.rect,
                monitor.bounds,
                self.scale_percent,
                Some(keys),
            );
        }
        self.tool_keys = Some(Arc::clone(keys));
        self
    }
}

/// The More tools menu: "Colour picker" with its key, centred under its `button`, inside
/// `bounds`. Pinning tools to the bar, the pin limit and the "New" badge are left out.
fn more_tools_menu(
    button: Rect,
    bar: Rect,
    bounds: Rect,
    scale: u32,
    keys: Option<&Arc<ToolKeys>>,
) -> Menu {
    // The width of the other menus with such keys: a key the user set may be long.
    let width_dip = if keys.is_some_and(|k| !k.color_picker.is_empty()) {
        COMMAND_WIDTH
    } else {
        MENU_WIDTH_DIP
    };
    let width = dip_to_px(width_dip, scale);
    let left = ((button.left + button.right) / 2 - width / 2)
        .min(bounds.right - width)
        .max(bounds.left);
    let menu = menu_at(
        vec![control(ControlId::ToolColorPicker, ControlState::Normal)],
        ControlId::MoreTools,
        left,
        bar.bottom,
        width_dip,
        scale,
    );
    Menu {
        tool_keys: keys.cloned(),
        ..menu
    }
}

/// The Text extractor's capture bar where the capture bar is on `monitor`: Back (only
/// when `can_return`, entered from the Snip capture bar); its two switches, "Automatically
/// copy text" (`auto_copy`) and "Remove line breaks" (`remove_line_breaks`), each checked
/// when on; "Copy all text", which can be used only with `words` found; Close. No mode
/// drop-down (a rectangle only), no Quick markup, no More tools, and no menu.
pub fn extractor_bar(
    monitor: &Monitor,
    auto_copy: bool,
    remove_line_breaks: bool,
    words: bool,
    can_return: bool,
) -> Bar {
    let group = |controls| Group {
        controls,
        track: false,
    };
    let copy_all = if words {
        ControlState::Normal
    } else {
        ControlState::Disabled
    };
    let mut groups = Vec::new();
    if can_return {
        groups.push(group(vec![(
            control(ControlId::Back, ControlState::Normal),
            BUTTON_DIP,
        )]));
    }
    groups.push(group(vec![
        (
            control(ControlId::ExtractorAutoCopy, checked_if(auto_copy)),
            BUTTON_DIP,
        ),
        (
            control(
                ControlId::ExtractorRemoveLineBreaks,
                checked_if(remove_line_breaks),
            ),
            BUTTON_DIP,
        ),
    ]));
    groups.push(group(vec![(
        control(ControlId::CopyAllText, copy_all),
        BUTTON_DIP,
    )]));
    groups.push(group(vec![(
        control(ControlId::Close, ControlState::Normal),
        BUTTON_DIP,
    )]));
    let b = monitor.bounds;
    let scale = monitor.scale_percent;
    let centre_x = b.left + (b.right - b.left) / 2;
    let top = b.top + dip_to_px(TOP_DIP, scale);
    let (rect, controls) = row(groups, scale, centre_x, top);
    Bar {
        rect,
        menu: Menu::none(),
        menu_aside: None,
        controls,
        scale_percent: scale,
        mode: Mode::Rectangle,
        ink: Vec::new(),
        tool_keys: None,
    }
}

/// Width of the colour value on the picker's bar (a swatch and the value's text), per
/// format, in DIPs: room for `#FFFFFF` and `rgb(255, 255, 255)`, and Copy's glyph.
// TODO(F7 observe): Snipping Tool's colour picker toolbar, plus 24
// DIPs for the glyph.
const HEX_VALUE_DIP: f32 = 136.0;
const RGB_VALUE_DIP: f32 = 196.0;
/// Width of the format drop-down (the format's name and a chevron), in DIPs.
const FORMAT_DIP: f32 = 68.0;
/// Width of the format menu, in DIPs.
const FORMAT_MENU_DIP: f32 = 120.0;

/// The colour picker's bar ("Colour picker toolbar") where the capture bar is on
/// `monitor`: Back; the colour `color` (`[b, g, r, a]`) as a swatch and its value in
/// `format`, which a click copies; the format drop-down (HEX, RGB; HSL is left out, the
/// spec names two); Close. A colour with alpha 0 is none fixed yet: the value cannot be
/// clicked, and shows nothing until the colour under the pointer is set as the bar's
/// [`Bar::ink`] of the value control (live, in the secondary ink). The colour is that ink.
pub fn color_picker_bar(
    monitor: &Monitor,
    color: [u8; 4],
    format: ColorFormat,
    copy_on_click: bool,
) -> Bar {
    color_picker_bar_for(monitor, color, format, copy_on_click, true)
}

/// [`color_picker_bar`], with Back only when `can_return` (opened from the capture bar's
/// More tools). Opened by its own key there is no capture bar to go back to: the bar
/// starts with the colour.
pub fn color_picker_bar_for(
    monitor: &Monitor,
    color: [u8; 4],
    format: ColorFormat,
    copy_on_click: bool,
    can_return: bool,
) -> Bar {
    let value_dip = match format {
        ColorFormat::Hex => HEX_VALUE_DIP,
        ColorFormat::Rgb => RGB_VALUE_DIP,
    };
    let value_id = format.value_id();
    let value_state = if color[3] == 0 {
        ControlState::Disabled
    } else {
        ControlState::Normal
    };
    let group = |controls| Group {
        controls,
        track: false,
    };
    let mut groups = Vec::with_capacity(4);
    if can_return {
        groups.push(group(vec![(
            control(ControlId::Back, ControlState::Normal),
            BUTTON_DIP,
        )]));
    }
    groups.extend([
        group(vec![
            (control(value_id, value_state), value_dip),
            (
                control(ControlId::ColorFormat, ControlState::Normal),
                FORMAT_DIP,
            ),
        ]),
        group(vec![(
            control(ControlId::CopyOnClick, checked_if(copy_on_click)),
            BUTTON_DIP,
        )]),
        group(vec![(
            control(ControlId::Close, ControlState::Normal),
            BUTTON_DIP,
        )]),
    ]);
    let b = monitor.bounds;
    let scale = monitor.scale_percent;
    let centre_x = b.left + (b.right - b.left) / 2;
    let top = b.top + dip_to_px(TOP_DIP, scale);
    let (rect, controls) = row(groups, scale, centre_x, top);
    let items = [
        (ControlId::FormatHex, format == ColorFormat::Hex),
        (ControlId::FormatRgb, format == ColorFormat::Rgb),
    ]
    .map(|(id, on)| control(id, checked_if(on)))
    .to_vec();
    let left = controls
        .iter()
        .find(|c| c.id == ControlId::ColorFormat)
        .map_or(rect.left, |c| c.rect.left);
    Bar {
        rect,
        menu: menu_at(
            items,
            ControlId::ColorFormat,
            left,
            rect.bottom,
            FORMAT_MENU_DIP,
            scale,
        ),
        menu_aside: None,
        controls,
        scale_percent: scale,
        mode: Mode::Rectangle,
        ink: vec![(value_id, color)],
        tool_keys: None,
    }
}

/// Space between a selection and its strip, in DIPs.
// TODO(F7 observe): where the Quick markup toolbar sits: `place_toolbar`.
pub(crate) const STRIP_GAP_DIP: f32 = 8.0;

/// The four-button strip (Pin, Copy, Save as, Discard) shown beside a finished selection while
/// Quick markup is on, placed by [`place_toolbar`] on `monitor`. The full Quick markup
/// toolbar replaces it. Its menu is empty and never opens.
pub fn selection_strip(monitor: &Monitor, selection: Rect) -> Bar {
    let scale = monitor.scale_percent;
    let buttons = [
        ControlId::Pin,
        ControlId::Copy,
        ControlId::Save,
        ControlId::Discard,
    ]
    .map(|id| (control(id, ControlState::Normal), BUTTON_DIP))
    .to_vec();
    let (rect, controls) = row(
        vec![Group {
            controls: buttons,
            track: false,
        }],
        scale,
        0,
        0,
    );
    let at = place_toolbar(
        selection,
        rect.size(),
        monitor.bounds,
        dip_to_px(STRIP_GAP_DIP, scale),
    );
    let bar = Bar {
        rect,
        controls,
        scale_percent: scale,
        mode: Mode::Rectangle,
        menu: Menu::none(),
        menu_aside: None,
        ink: Vec::new(),
        tool_keys: None,
    };
    bar.translate(at.x - rect.left, at.y - rect.top)
}

#[cfg(test)]
mod tests {
    use snip_geometry::{Mode, Monitor, MonitorId, Rect};

    use super::{capture_bar, extractor_bar};
    use crate::controls::{ControlId, ControlState, access_keys};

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

    fn ids(bar: &crate::controls::Bar) -> Vec<ControlId> {
        bar.controls.iter().map(|c| c.id).collect()
    }

    #[test]
    fn capture_bar_shows_text_extractor_when_text_enabled_and_photo() {
        use ControlId::*;
        let bar = capture_bar(&monitor(), Mode::Rectangle, true, true, false, true);
        assert_eq!(
            ids(&bar),
            [
                ModeMenu,
                Photo,
                Video,
                QuickMarkup,
                ToolTextExtractor,
                MoreTools,
                Close,
            ]
        );
        let btn = bar
            .controls
            .iter()
            .find(|c| c.id == ToolTextExtractor)
            .expect("text extractor button");
        assert_eq!(btn.tooltip, "Text extractor");
        assert_eq!(btn.icon, '\u{F683}');
        assert_eq!(btn.state, ControlState::Normal);
        assert_eq!(access_keys(ToolTextExtractor), Some("TE"));
    }

    #[test]
    fn capture_bar_hides_text_extractor_in_video_or_when_text_off() {
        use ControlId::*;
        let text_off = capture_bar(&monitor(), Mode::Rectangle, true, true, false, false);
        assert_eq!(
            ids(&text_off),
            [ModeMenu, Photo, Video, QuickMarkup, MoreTools, Close]
        );
        let video = capture_bar(&monitor(), Mode::Rectangle, true, true, true, true);
        assert_eq!(ids(&video), [ModeMenu, Photo, Video, Close]);
    }

    #[test]
    fn color_picker_bar_shows_back_only_when_can_return() {
        use super::{color_picker_bar, color_picker_bar_for};
        use crate::controls::Bar;
        use crate::controls::magnifier::ColorFormat as Format;
        use ControlId::*;
        let m = monitor();
        let direct = color_picker_bar_for(&m, [0; 4], Format::Hex, true, false);
        assert_eq!(ids(&direct), [HexValue, ColorFormat, CopyOnClick, Close]);
        let from_more_tools = color_picker_bar(&m, [0; 4], Format::Hex, true);
        assert_eq!(
            ids(&from_more_tools),
            [Back, HexValue, ColorFormat, CopyOnClick, Close]
        );
        // Both centred at the top of the monitor.
        let centre = |b: &Bar| (b.rect.left + b.rect.right) / 2;
        assert!((centre(&direct) - centre(&from_more_tools)).abs() <= 1);
        assert_eq!(direct.rect.top, from_more_tools.rect.top);
    }

    #[test]
    fn extractor_bar_shows_back_only_when_can_return() {
        use ControlId::*;
        let direct = extractor_bar(&monitor(), false, true, false, false);
        assert_eq!(
            ids(&direct),
            [
                ExtractorAutoCopy,
                ExtractorRemoveLineBreaks,
                CopyAllText,
                Close,
            ]
        );
        let submode = extractor_bar(&monitor(), false, true, false, true);
        assert_eq!(
            ids(&submode),
            [
                Back,
                ExtractorAutoCopy,
                ExtractorRemoveLineBreaks,
                CopyAllText,
                Close,
            ]
        );
        let back = submode
            .controls
            .iter()
            .find(|c| c.id == Back)
            .expect("back button");
        assert_eq!(back.tooltip, "Back to main screen capture controls");
        assert_eq!(back.state, ControlState::Normal);
    }
}
