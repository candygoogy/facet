//! The small control set: icon buttons in bars, a drop-down menu, their
//! layout, input handling and painting.
//!
//! Layout and input handling are pure and work in physical pixels on the virtual desktop;
//! painting takes a [`Painter`](crate::Painter) whose origin is the virtual desktop's.

mod capture_bar;
mod chip;
mod clip_bar;
mod content_dialog;
mod copied;
mod countdown;
mod editor;
mod extractor;
mod flyout;
mod game_hud;
mod gif_panel;
mod key_tips;
mod layout;
mod lens;
mod looks;
mod magnifier;
mod marks_motion;
mod menu;
mod motion;
pub(crate) mod paint;
pub(crate) mod preview;
mod record_bar;
mod slider;
mod text_layer;
mod timeline_bar;
pub(crate) mod toast;
mod toolbar;
mod tooltip;
mod tray_menu;

pub use capture_bar::{
    capture_bar, color_picker_bar, color_picker_bar_for, extractor_bar, menu_keys, selection_strip,
};
pub use chip::{Chip, chip_tooltip, paint_chip, paint_chip_with, place_qr_row, qr_chip};
pub(crate) use chip::{on_accent, paint_chip_in};
pub use clip_bar::{
    CLIP_DELETE_FOR_GOOD, CLIP_ROW_DIP, ClipBarState, ClipLook, VolumeFlyout, clip_bar, clip_label,
    format_exact, paint_clip_bar, paint_volume_flyout, volume_flyout,
};
pub use content_dialog::{DialogContent, content_dialog, paint_content_dialog};
pub(crate) use copied::paint_copy_glyph;
pub use copied::{
    COPIED_GLYPH, COPIED_IN, COPIED_OUT, COPIED_SHOWS, COPIED_TIP, CopiedCheck, CopyFade,
    CopyFades, confirms_copy,
};
pub use countdown::{
    COUNTDOWN_DISC_DIP, COUNTDOWN_SECONDS, CountdownFrame, countdown_frame, countdown_leave,
    countdown_rect, countdown_zero, paint_countdown,
};
pub use editor::{
    COMMAND_ROW_DIP, command_row, command_row_dividers, command_row_min_height,
    command_row_min_width, crop_marks_reach, editor_picker_bar, paint_canvas, paint_canvas_faded,
    paint_crop, paint_crop_with, paint_picture_edge, paint_picture_edge_faded,
    paint_picture_shadow,
};
pub(crate) use extractor::conic_pixels;
pub use extractor::{
    ExtractorGlow, GLOW_FADE, GLOW_TURN_DEG_PER_MS, GLOW_WIDEST_DIP, conic_colour, extractor_glow,
    glow_colour,
};
pub use extractor::{SCAN_GLOW_DELAY, glow_reach_px, paint_extractor_glow, scan_glow};
pub(crate) use flyout::paint_flyout_in;
pub use flyout::{
    Behind, Flyout, FlyoutKind, FormatAction, FormatBar, FormatMenu, ZOOM_SLIDER_END, flyout,
    flyout_offset, paint_flyout, paint_flyout_with,
};
pub use game_hud::{
    GAME_HUD_BADGE_DIP, GAME_HUD_INSET_DIP, GAME_HUD_LIVE_OPACITY, GAME_HUD_PILL_HEIGHT_DIP,
    GameHudClock, GameHudFrame, GameHudMetrics, GameHudOutcome, GameHudPhase, measure_game_hud,
    paint_game_hud, paint_game_hud_with,
};
pub use gif_panel::{
    GIF_TOO_LONG_MESSAGE, GIF_TOO_LONG_TITLE, GIF_WIDTHS, GifPanelState, format_size, gif_panel,
    gif_too_long_dialog, paint_gif_panel, paint_gif_too_long_dialog,
};
pub use key_tips::{KeyMatch, KeyTip, KeyTips, access_keys, bar_key_tips, paint_key_tips};
pub use layout::place_toolbar;
pub(crate) use lens::prepare_lens;
pub use lens::{LENS_SIDE_DIP, LENS_ZOOM, Lens, LensLook, LensMotion, LensView, LensZoom, lens};
pub use looks::{
    BUTTON_BLEND, BarLooks, FlyoutLooks, KNOB_MORPH, KNOB_SLIDE, Looks, Pace, RING_FADE, ROW_FADE,
    SEGMENT_GLIDE, ScalarBlend, SwitchMotion, button_pace, row_pace, segment_glide,
    thumb_centre_dip,
};
pub(crate) use magnifier::prepare_magnifier;
pub use magnifier::{
    Cells, ColorFormat, MAGNIFIER_CELLS, MAGNIFIER_FLIP, Magnifier, MagnifierGlide, MagnifierView,
    Readout, cells_around, format_hex, format_rgb, magnifier, paint_magnifier, position_text,
};
pub use marks_motion::{
    CropLook, CropMotion, LightFade, LineOpacity, MARKS_FADE, MARKS_GROW, MarksGhost,
    SelectionAnimations, SelectionMotion, Spring, ZoneLineView, appear_curves, appear_out_px,
    marks_leave,
};
pub use menu::{BarResponse, CaptionCommand, Menu, MenuKey, TextMenuItem, TextMenuKind, text_menu};
pub use motion::{
    Appear, Appearing, BAR, BLEND, BarAnimations, Blend, CLOSE, COMMAND_MENU_OPEN, Category,
    ChipAnimations, DIALOG, Entrance, FLYOUT, FLYOUT_OPEN, FLYOUT_SLIDE_DIP, HintOpacity, LENS,
    LOUPE, MARKS_EXIT_MS, MENU, MORPH, MOVING_FADE, Morph, Motion, Presence, QUICK_LEAVE,
    RECORD_MORPH_MS, RecordMorph, StripMorph, TIP, TOOLBAR_SLIDE_DIP, UNFOLD, flyout_opening,
    quick_leave, record_morph_share, same_flyout,
};
pub use paint::bar_appearing;
pub(crate) use paint::{
    LABEL_SHADOW_PX, label_rect, paint_bar_moving, paint_main_bar, paint_passing_label,
    paint_record_morph, paint_strip_morph,
};
pub use paint::{SwitchLook, paint_bar, paint_bar_with, paint_command_row};
pub use record_bar::{
    BORDER_DIP, BORDER_FADE_MS, BORDER_REACH_PX, MicMeter, PULSE_FRAME_MS, RECORD_BAR_NAME, RecMic,
    RecordBarState, RecordBarView, StartBarState, border_opacity, border_rect, format_elapsed,
    meter_follow, mic_cell, mic_share, paint_border, paint_mic_cell, paint_record_bar,
    paint_time_slot, paused_word_share, record_bar, record_dot, size_text, start_bar, start_size,
    time_slot_repaint_ms,
};
#[cfg(feature = "scrolling")]
pub use record_bar::{
    SCROLL_BAR_NAME, SCROLL_RAIL_DIP, SCROLL_RAIL_GAP_DIP, ScrollBarState, ScrollBarView,
    ScrollRail, paint_scroll_bar, paint_scroll_rail, scroll_bar, scroll_rail_spans, scroll_slot_px,
    scroll_slot_text, scroll_start_bar,
};
pub use record_bar::{
    SLOT_GLIDE_MS, glide_slot_px, record_bar_counting, record_bar_with_slot, record_slot_px,
    slot_fit_key, slot_glide_share, start_bar_with_slot, start_slot_px,
};
pub use slider::Slider;
pub(crate) use text_layer::paint_text_highlights;
pub use text_layer::{
    Highlights, TEXT_LAYER_REACH_PX, WordLines, WordRange, paint_text_layer, paint_text_layer_faded,
};
pub use timeline_bar::{TimelineBar, TimelineView, paint_timeline_bar, timeline_bar};
pub use toolbar::{
    RecordAction, TextTools, ToolbarKind, crop_toolbar, markup_toolbar, markup_toolbar_with_pin,
};
pub use tooltip::{
    Crumb, START_OVER_AGAIN_HINT, START_OVER_HINT, Tooltip, hint_at_zone, hint_beside,
    hint_runs_width, hint_text_width, paint_tooltip, paint_tooltip_tabular, paint_tooltip_with,
    pin_rect_at_zone, prepare_hint, tooltip_above, tooltip_for,
};
pub(crate) use tooltip::{hint_shadow_reach_px, paint_hint_at, paint_hint_with};
pub use tray_menu::{
    TRAY_MENU_GAP_DIP, TRAY_MENU_TITLE, TrayItem, TrayKey, TrayMenu, TrayMenuContent, TrayMenuView,
    TrayResponse, paint_tray_menu, pin_opacity_thumb_state, place_tray_menu, tray_menu,
};

use snip_geometry::{Mode, Point, Rect, Size};
use std::sync::Arc;

/// What a control or menu item does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ControlId {
    /// The mode drop-down button; it opens the mode menu.
    ModeMenu,
    /// Rectangle mode (a menu item).
    ModeRectangle,
    /// Window mode (a menu item).
    ModeWindow,
    /// Full-screen mode (a menu item).
    ModeFullScreen,
    /// Freeform mode (a menu item).
    ModeFreeform,
    #[cfg(feature = "scrolling")]
    /// Scrolling capture (a menu item): a part picked as in Rectangle mode is scrolled and
    /// joined into one tall picture.
    ModeScrolling,
    /// The photo side of the photo and video switch.
    Photo,
    /// The video side of the photo and video switch.
    Video,
    /// The Quick markup switch.
    QuickMarkup,
    /// Closes the overlay.
    Close,
    /// Copies the selection (the strip shown with Quick markup on).
    Copy,
    /// Saves the selection as a file (the strip).
    Save,
    /// Discards the selection and closes the overlay (the strip).
    Discard,
    /// Pins the selection to the screen (the strip, first in the finishing group).
    Pin,
    /// The Select tool ("Select (Ctrl + W)"): moves shapes, text and blurs.
    Select,
    /// The pen tool; again while active, its flyout.
    Pen,
    /// The highlighter tool; again while active, its flyout.
    Highlighter,
    /// The eraser tool; again while active, its flyout.
    Eraser,
    /// "Erase all mark-ups", in the eraser's flyout.
    EraseAll,
    /// The shapes tool; again while active, its flyout.
    Shapes,
    /// Adds a text annotation independently of Scan text.
    AddText,
    /// A text formatting command.
    Format(FormatAction),
    /// The rectangle in the shapes flyout ("Square" in Snipping Tool).
    ShapeRectangle,
    /// The oval in the shapes flyout.
    ShapeOval,
    /// The straight line in the shapes flyout.
    ShapeLine,
    /// The arrow in the shapes flyout.
    ShapeArrow,
    /// The outline colour button of the shapes flyout.
    OutlineColor,
    /// The fill colour button of the shapes flyout.
    FillColor,
    /// The editor's crop tool.
    Crop,
    /// Applies the crop.
    CropApply,
    /// Cancels the crop.
    CropCancel,
    /// The colour picker.
    ColorPick,
    /// Undo.
    Undo,
    /// Redo.
    Redo,
    /// The editor's Save as.
    SaveAs,
    /// The editor's zoom button and flyout.
    Zoom,
    /// Zoom in.
    ZoomIn,
    /// Zoom out.
    ZoomOut,
    /// Fit to window.
    ZoomFit,
    /// 100 %.
    ZoomActual,
    /// The zoom flyout's slider, from "Best fit" to "Maximum zoom".
    ZoomLevel,
    /// The editor's More (…) menu.
    More,
    /// "Save", over the open file, in the More menu.
    MoreSave,
    /// "Pin to screen", in the More menu: the picture as it is now, pinned.
    MorePin,
    /// "Open screenshots folder", in the More menu.
    MoreFolder,
    /// "Settings", in the More menu: Facet's Settings window.
    MoreSettings,
    /// A colour of the palette (its index; 30 is No fill).
    Swatch(u8),
    /// The thickness slider.
    Thickness,
    /// The blur tool ("Blur (Ctrl + U)"); again while active, its flyout.
    Blur,
    /// "Blur", the blur flyout's first look.
    BlurLookBlur,
    /// "Pixelate", the blur flyout's second look.
    BlurLookPixelate,
    /// "Black box", the blur flyout's third look: the Blur tool draws solid black.
    BlurLookBlackBox,
    /// The "Blur intensity" slider of the blur flyout.
    BlurStrength,
    /// The capture bar's More tools drop-down; it opens the More tools menu.
    MoreTools,
    /// "Colour picker", in the More tools menu.
    ToolColorPicker,
    /// "Text extractor", on the capture bar: enters Text extractor mode on the open overlay.
    ToolTextExtractor,
    /// Back to the capture bar from the colour picker or Text extractor.
    Back,
    /// The colour picker's format drop-down; it opens the format menu.
    ColorFormat,
    /// HEX, in the format menu.
    FormatHex,
    /// RGB, in the format menu.
    FormatRgb,
    /// The picked colour as HEX: clicking it copies the text.
    HexValue,
    /// The picked colour as RGB: clicking it copies the text.
    RgbValue,
    /// The colour picker's "Copy on click" toggle: on, a click on a pixel copies its colour.
    CopyOnClick,
    /// "Copy", in the editor's right-click menu.
    MenuCopy,
    /// "Save as", in the editor's right-click menu.
    MenuSaveAs,
    /// "Delete" (the selected shape), in the editor's right-click menu.
    MenuDelete,
    /// "Undo", in the editor's right-click menu.
    MenuUndo,
    /// "Redo", in the editor's right-click menu.
    MenuRedo,
    /// "Scan text": shows the recognised text and the text tools; pressed while they show.
    ScanText,
    /// "Copy all text", while Scan text is on.
    CopyAllText,
    /// "Copy selected text (Ctrl + C)", while Scan text is on.
    CopySelectedText,
    /// The Text extractor's "Automatically copy text" switch.
    ExtractorAutoCopy,
    /// The Text extractor's "Remove line breaks" switch.
    ExtractorRemoveLineBreaks,
    /// "Quick redact": covers the email addresses and phone numbers the options pick.
    QuickRedact,
    /// The chevron beside Quick redact; it opens the Quick redact options flyout.
    RedactOptions,
    /// The "Email addresses" switch row of the Quick redact options.
    RedactEmails,
    /// The "Phone numbers" switch row of the Quick redact options.
    RedactPhones,
    /// "Remove all redactions", in the Quick redact options.
    RemoveAllRedactions,
    /// The primary button of the chip of QR code `n` (Open link, Send email, Call phone
    /// number).
    QrPrimary(u8),
    /// The copy button of the chip of QR code `n`.
    QrCopy(u8),
    /// An item of the text menu, the right-click menu over recognised text.
    TextMenu(TextMenuItem),
    /// An editable caption's text or frame command.
    CaptionCommand(CaptionCommand),
    /// "Start recording" on the standing overlay markup toolbar (combined capture mode).
    RecordSelection,
    /// "Start" on the Start bar under a recording zone: starts the recording.
    RecStart,
    /// The record bar's elapsed time: not a button (always disabled), painted by
    /// [`paint_record_bar`].
    RecTime,
    /// The Start bar's zone size, in physical pixels: not a button (always disabled), in
    /// the place of the record bar's time.
    RecZoneSize(Size),
    /// Combined capture mode's non-interactive red-dot "Record" badge on the capture bar
    /// when opened via Win+Shift+R (selecting an area starts recording immediately).
    InstantRecordBadge,
    /// "Pause recording" / "Resume recording", on the record bar.
    RecPause,
    /// "Stop recording", on the record bar.
    RecStop,
    /// "Discard recording", on the record bar.
    RecDiscard,
    #[cfg(feature = "scrolling")]
    /// The scroll bar's front slot: the picture's height so far and who scrolls. Not a
    /// button; `paint_scroll_bar` paints it.
    ScrollHeight,
    #[cfg(feature = "scrolling")]
    /// "Done", on the scroll bar: keep the picture.
    ScrollDone,
    /// The record bar's system sound switch.
    RecSystemSound,
    /// The record bar's microphone switch.
    RecMicrophone,
    /// The clip window's timeline (its thumb takes the keyboard focus).
    ClipTimeline,
    /// The clip window's Play / Pause button.
    ClipPlay,
    /// Mute / Unmute, in the clip window's volume flyout.
    ClipMute,
    /// The clip window's Volume button; it opens the volume flyout.
    ClipVolume,
    /// "Trim" in the clip bar: trim mode (Ctrl + E).
    ClipTrim,
    /// "Create GIF" in the clip bar: the GIF panel (Ctrl + G).
    ClipGif,
    /// Copies the clip's file (Ctrl + C).
    ClipCopy,
    /// Saves the clip elsewhere (Ctrl + S).
    ClipSaveAs,
    /// Opens the screen recordings folder.
    ClipFolder,
    /// Moves the clip's file to the Recycle Bin and closes the window (Delete).
    ClipDelete,
    /// Applies the trim (Enter).
    TrimApply,
    /// Leaves trim mode (Esc).
    TrimCancel,
    /// The trim range's start handle.
    TrimStart,
    /// The trim range's end handle.
    TrimEnd,
    /// The GIF panel's High quality (24 frames a second).
    GifHigh,
    /// The GIF panel's Low quality (12 frames a second).
    GifLow,
    /// A width of the GIF panel, in pixels (480, 640 or 800).
    GifWidth(u32),
    /// The GIF panel's Copy: the GIF to the clipboard.
    GifCopy,
    /// The GIF panel's Export: the GIF to a file.
    GifExport,
    /// Continue, in the too-long dialog.
    GifContinue,
    /// Cancel, in the too-long dialog.
    GifCancel,
    /// A content dialog's primary button (the accent one, its default).
    DialogPrimary,
    /// A content dialog's secondary button.
    DialogSecondary,
    /// A content dialog's close button (Cancel; Esc).
    DialogClose,
}

impl ControlId {
    /// The menu item of `mode`.
    pub fn of_mode(mode: Mode) -> ControlId {
        match mode {
            Mode::Rectangle => ControlId::ModeRectangle,
            Mode::Window => ControlId::ModeWindow,
            Mode::FullScreen => ControlId::ModeFullScreen,
            Mode::Freeform => ControlId::ModeFreeform,
        }
    }

    /// The mode of a mode menu item.
    pub fn mode(self) -> Option<Mode> {
        match self {
            ControlId::ModeRectangle => Some(Mode::Rectangle),
            ControlId::ModeWindow => Some(Mode::Window),
            ControlId::ModeFullScreen => Some(Mode::FullScreen),
            ControlId::ModeFreeform => Some(Mode::Freeform),
            _ => None,
        }
    }

    /// What Narrator calls it, where that differs from its label (table 5 of its strings): the Quick redact options' switch rows.
    pub fn narrator_name(self) -> Option<&'static str> {
        match self {
            ControlId::RedactEmails => Some("Redact email addresses"),
            ControlId::RedactPhones => Some("Redact phone numbers"),
            _ => None,
        }
    }
}

/// How a control looks now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ControlState {
    /// At rest.
    Normal,
    /// The pointer is over it.
    Hovered,
    /// The pointer is pressed on it.
    Pressed,
    /// Switched on: the current mode, or a switch that is on.
    Checked,
    /// Cannot be used now; skipped by clicks, by Tab and by the arrow keys.
    Disabled,
}

/// One icon button, or one item of a menu.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Control {
    /// What it does.
    pub id: ControlId,
    /// Where it is, in physical pixels.
    pub rect: Rect,
    /// How it looks now. The overlay sets `Pressed`; [`Bar::hover`] sets `Hovered`.
    pub state: ControlState,
    /// The tooltip of a button, or the label of a menu item, as Snipping Tool has it.
    pub tooltip: &'static str,
    /// Its glyph in [`ICON_FONT`](crate::ICON_FONT), or the UI font for Add text.
    pub icon: char,
    /// A copy button that confirms a copy in place: it shows the check instead of Copy's
    /// glyph, its tooltip "Copied" ([`CopiedCheck::mark`]).
    pub copied: bool,
}

/// A row of icon buttons on a rounded panel, with the mode menu.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct Bar {
    /// The panel, in physical pixels.
    pub rect: Rect,
    /// The buttons, left to right, which is also the Tab order.
    pub controls: Vec<Control>,
    /// The scale of the monitor it is on, in percent (100 = 96 DPI).
    pub scale_percent: u32,
    /// The current mode: checked in the menu, its icon on the drop-down button.
    pub mode: Mode,
    /// The menu of a drop-down button: the one open, if any, else the bar's first
    /// drop-down's (the mode menu on the capture bar).
    pub menu: Menu,
    /// The menu of the bar's other drop-down (More tools on the capture bar), kept here
    /// while `menu` holds the first one's; the two change places while it is open.
    pub menu_aside: Option<Menu>,
    /// The ink colour shown under a pen or highlighter button, `[b, g, r, a]`.
    pub ink: Vec<(ControlId, [u8; 4])>,
    /// The keys that open its tools from anywhere ([`Bar::with_tool_keys`]).
    pub tool_keys: Option<Arc<ToolKeys>>,
}

/// The keys that open the capture bar's tools from anywhere, as the settings have them, one
/// keycap each ("Win", "Shift", "T"); empty for a tool without one.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct ToolKeys {
    /// The Text extractor's.
    pub text_extractor: Vec<String>,
    /// The colour picker's.
    pub color_picker: Vec<String>,
}

impl ToolKeys {
    /// The keys of tool `id`; none for any other control.
    pub fn of(&self, id: ControlId) -> &[String] {
        match id {
            ControlId::ToolTextExtractor => &self.text_extractor,
            ControlId::ToolColorPicker => &self.color_picker,
            _ => &[],
        }
    }
}

// Appearing keeps the last frame for a fade-out. Reuse its buffers when a button
// changes state or the bar moves with the selection.
impl Clone for Bar {
    fn clone(&self) -> Self {
        Self {
            controls: self.controls.clone(),
            menu: self.menu.clone(),
            menu_aside: self.menu_aside.clone(),
            ink: self.ink.clone(),
            tool_keys: self.tool_keys.clone(),
            ..*self
        }
    }

    fn clone_from(&mut self, source: &Self) {
        self.rect = source.rect;
        self.controls.clone_from(&source.controls);
        self.scale_percent = source.scale_percent;
        self.mode = source.mode;
        self.menu.clone_from(&source.menu);
        self.menu_aside.clone_from(&source.menu_aside);
        self.ink.clone_from(&source.ink);
        self.tool_keys.clone_from(&source.tool_keys);
    }
}

impl Bar {
    /// The keys that open its tool `id` from anywhere, as its tooltip has them ("Win +
    /// Shift + T"); `None` without any.
    pub fn tool_shortcut(&self, id: ControlId) -> Option<String> {
        let keys = self.tool_keys.as_ref()?.of(id);
        (!keys.is_empty()).then(|| keys.join(" + "))
    }

    /// A copy moved by `dx`, `dy`, menu included.
    pub fn translate(&self, dx: i32, dy: i32) -> Bar {
        let mut b = self.clone();
        b.rect = b.rect.translate(dx, dy);
        for m in std::iter::once(&mut b.menu).chain(b.menu_aside.as_mut()) {
            m.rect = m.rect.translate(dx, dy);
            for c in &mut m.items {
                c.rect = c.rect.translate(dx, dy);
            }
        }
        for c in &mut b.controls {
            c.rect = c.rect.translate(dx, dy);
        }
        b
    }

    /// This bar with each button's look taken from the button of the same id in `old`, so
    /// a bar placed again (the strip following its selection) keeps its hovered, pressed,
    /// checked and disabled buttons as they were. Buttons `old` lacks keep theirs.
    #[must_use]
    pub fn with_states_of(mut self, old: &Bar) -> Bar {
        for c in &mut self.controls {
            if let Some(o) = old.controls.iter().find(|o| o.id == c.id) {
                c.state = o.state;
            }
        }
        self
    }

    /// Whether `id` is one of the bar's drop-down buttons, which open a menu.
    pub fn is_dropdown(&self, id: ControlId) -> bool {
        let has_button = self.controls.iter().any(|c| c.id == id);
        let first = self.menu.button == id && !self.menu.items.is_empty();
        let other = self.menu_aside.as_ref().is_some_and(|m| m.button == id);
        has_button && (first || other)
    }

    /// What is under `p`: an enabled menu item while the menu is open, otherwise an
    /// enabled button.
    pub fn hit(&self, p: Point) -> Option<ControlId> {
        let list = if self.menu.open {
            &self.menu.items
        } else {
            &self.controls
        };
        list.iter()
            .find(|c| c.state != ControlState::Disabled && c.rect.contains(p))
            .map(|c| c.id)
    }

    /// The control that gets keyboard focus after `from` with Tab (before it with
    /// Shift+Tab, `backwards`), wrapping around and skipping disabled controls. From no
    /// focus it is the first control (the last one backwards).
    pub fn next_focus(&self, from: Option<ControlId>, backwards: bool) -> ControlId {
        let enabled: Vec<ControlId> = self
            .controls
            .iter()
            .filter(|c| c.state != ControlState::Disabled)
            .map(|c| c.id)
            .collect();
        let n = enabled.len();
        if n == 0 {
            return ControlId::Close;
        }
        // Where `from` is, or would be if it is disabled, among the enabled controls.
        let at = from.and_then(|id| {
            let all = self.controls.iter().position(|c| c.id == id)?;
            Some(
                self.controls[..all]
                    .iter()
                    .filter(|c| c.state != ControlState::Disabled)
                    .count(),
            )
        });
        let current_enabled = from.is_some_and(|id| enabled.contains(&id));
        let next = match (at, backwards) {
            (None, false) => 0,
            (None, true) => n - 1,
            (Some(i), false) if current_enabled => (i + 1) % n,
            (Some(i), false) => i % n,
            (Some(i), true) => (i + n - 1) % n,
        };
        enabled.get(next).copied().unwrap_or(ControlId::Close)
    }
}
