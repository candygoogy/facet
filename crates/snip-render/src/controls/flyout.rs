//! Flyouts under the markup toolbar's buttons: colours and thickness, shapes, blur, erase
//! all, zoom and More (the
//! blur flyout follows the pen flyout's look); the Quick redact options with their switch
//! rows; and the right-click menus.
//!
//! Layout is pure and final from the first frame; opening only changes painting.

use snip_draw::{BLUR_STRENGTHS, BlurToolLook, Color, PALETTE, ShapeKind, Style, TRANSPARENT};
use snip_geometry::design::{keycap, menu};
use snip_geometry::{Point, PointF, Rect, RectF, dip_to_px};

use super::capture_bar::{CHEVRON, menu_keys, new_control};
use super::looks::thumb_centre_dip;
use super::motion::{DIP_DIP, FLYOUT_SLIDE_DIP, Motion};
use super::paint::{
    SWITCH_TRACK_DIP, SliderParts, SwitchLook, fade, focus_ring_around, glyph, mix, paint_keycaps,
    paint_slider, paint_switch, panel, theme,
};
use super::slider::Slider;
use super::{CaptionCommand, Control, ControlId, ControlState, TextMenuKind};
use crate::painter::{Backdrop, ICON_FONT, Painter, TextAlign, TextStyle, UI_FONT, Under};
use crate::renderer::Image;
use snip_text::REDACT_WARNING;

mod frame;
mod spotlight;
pub use frame::{FrameItem, FramePanel, FrameSlider};
pub use spotlight::{SpotItem, SpotPanel};
mod format;
pub use format::{FormatAction, FormatBar, FormatMenu};

const NARROW_PANEL: f32 = 232.;

/// Frame and Spotlight share a breakpoint. Keep a little slack on the
/// way down so a resize around the boundary can't repeatedly refit the image.
#[derive(Clone, Copy, Debug, Default)]
pub struct PanelLayout {
    wide: bool,
}

impl PanelLayout {
    /// Track the editor client width in physical pixels at the given scale percent.
    pub fn resize(&mut self, width: i32, scale: u32) {
        self.wide = width >= dip_to_px(if self.wide { 948. } else { 980. }, scale);
    }

    /// As [`flyout`], using the editor row's current layout.
    pub fn flyout(
        self,
        kind: FlyoutKind,
        anchor: Rect,
        bounds: Rect,
        scale: u32,
        style: &Style,
    ) -> Flyout {
        layout_flyout(kind, anchor, bounds, scale, style, !self.wide)
    }
}

/// Which flyout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FlyoutKind {
    /// Frame options in the editor.
    Frame(FramePanel),
    /// Spotlight editing controls.
    Spotlight(SpotPanel),
    /// Formatting controls attached to the text tool.
    Caption(FormatBar),
    /// The pen's colours and thickness.
    Pen,
    /// The highlighter's colours and thickness.
    Highlighter,
    /// "Erase all mark-ups".
    Eraser,
    /// The four shapes (the current one raised), outline, fill and thickness.
    Shapes(ShapeKind),
    /// Blur, Pixelate or Black box (the current one raised) and "Blur intensity" ("Pixel
    /// size" with Pixelate; no slider with Black box).
    Blur,
    /// The colours for a shape's outline (from the shapes flyout).
    OutlineColors,
    /// The colours for a shape's fill, with No fill.
    FillColors,
    /// The editor's zoom commands.
    Zoom,
    /// The editor's More menu; `save` when the picture has a file to save over, `pin` while
    /// Pin to screen is on (`[screenshots] pins`).
    More {
        /// "Save" is offered.
        save: bool,
        /// "Pin to screen" is offered.
        pin: bool,
    },
    /// The editor's right-click menu on the picture: Copy, Save as, Delete (only `delete`:
    /// a shape is selected), Undo and Redo (disabled when there is nothing to undo or
    /// redo). It opens with its top-left corner at the anchor, the pointer.
    Context {
        /// "Delete" is offered.
        delete: bool,
        /// "Undo" is enabled.
        undo: bool,
        /// "Redo" is enabled.
        redo: bool,
    },
    /// The Quick redact options: the "Email addresses" and "Phone numbers" switch rows (each
    /// on or off, as here), "Remove all redactions" and the reminder to check the result.
    Redact {
        /// Quick redact covers email addresses.
        emails: bool,
        /// Quick redact covers phone numbers.
        phones: bool,
    },
    /// The right-click menu for an editable caption, anchored at the pointer.
    CaptionMenu {
        /// Show commands for the box when true and its text otherwise.
        frame: bool,
        /// Some characters in the caption are selected.
        selection: bool,
        /// An edit can be undone.
        undo: bool,
        /// An edit can be redone.
        redo: bool,
        /// The box can be reset to zero rotation.
        rotated: bool,
        /// Another layer is in front of this one.
        forward: bool,
        /// Another layer is behind this one.
        backward: bool,
    },
    /// The text menu, the right-click menu over recognised text ([`super::text_menu`]). It
    /// opens at the pointer, as [`FlyoutKind::Context`].
    TextMenu(TextMenuKind),
}

/// A laid-out flyout, in physical pixels.
#[derive(Debug, PartialEq)]
pub struct Flyout {
    /// Which flyout.
    pub kind: FlyoutKind,
    /// Its panel.
    pub rect: Rect,
    /// Its buttons, items and swatches (a swatch is also a control, for its state).
    pub controls: Vec<Control>,
    /// Its colour swatches: id, colour, place.
    pub swatches: Vec<(ControlId, Color, Rect)>,
    /// Its thickness slider (the zoom slider in the zoom flyout).
    pub slider: Option<Slider>,
    /// The zoom flyout's zoom, in percent, shown over its slider ([`Flyout::set_zoom`]).
    pub zoom_percent: Option<u32>,
    /// The scale it was laid out at, in percent.
    pub scale_percent: u32,
    /// The style it was made from (the shapes flyout shows the outline and fill colours).
    pub style: Style,
    /// It opens below its anchor (the toolbar, the pointer), not above: it slides in from
    /// above while it opens ([`flyout_offset`]).
    pub below: bool,
}

// A slider drag changes the value every frame, but the controls and swatches
// still fit in the buffers Appearing already holds.
impl Clone for Flyout {
    fn clone(&self) -> Self {
        Self {
            controls: self.controls.clone(),
            swatches: self.swatches.clone(),
            ..*self
        }
    }

    fn clone_from(&mut self, source: &Self) {
        self.kind = source.kind;
        self.rect = source.rect;
        self.controls.clone_from(&source.controls);
        self.swatches.clone_from(&source.swatches);
        self.slider = source.slider;
        self.zoom_percent = source.zoom_percent;
        self.scale_percent = source.scale_percent;
        self.style = source.style;
        self.below = source.below;
    }
}

impl std::hash::Hash for Flyout {
    /// What decides how it looks: equal hashes, equal pictures (the style shows through the
    /// checked swatch, the shape and the slider's value).
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        self.kind.hash(h);
        self.rect.hash(h);
        self.controls.hash(h);
        self.slider.map(|s| s.value.to_bits()).hash(h);
        self.zoom_percent.hash(h);
        self.scale_percent.hash(h);
        let s = &self.style;
        for (c, w) in [s.pen, s.highlighter, s.shape_outline] {
            (c, w.to_bits()).hash(h);
        }
        s.shape_fill.hash(h);
        s.blur.hash(h);
    }
}

impl Flyout {
    /// Whether this panel uses stacked sliders and the smaller canvas margin.
    pub fn narrow_panel(&self) -> bool {
        matches!(self.kind, FlyoutKind::Frame(_) | FlyoutKind::Spotlight(_))
            && self.rect.width() as i32 <= dip_to_px(NARROW_PANEL, self.scale_percent)
    }

    /// What is under `p`: an enabled control or swatch, or the slider's row.
    pub fn hit(&self, p: Point) -> Option<ControlId> {
        if let Some(c) = self
            .controls
            .iter()
            .find(|c| c.state != ControlState::Disabled && c.rect.contains(p))
        {
            return Some(c.id);
        }
        let s = self.slider?;
        let row = Rect {
            left: s.thumb.left.min(s.track.left),
            top: s.thumb.top,
            right: s.thumb.right.max(s.track.right),
            bottom: s.thumb.bottom,
        };
        row.contains(p).then_some(self.slider_id())
    }

    /// Whether the switch row `id` is on; `None` when `id` is not one of this flyout's
    /// switch rows.
    pub fn switch(&self, id: ControlId) -> Option<bool> {
        match (self.kind, id) {
            (FlyoutKind::Frame(panel), ControlId::FrameItem(FrameItem::Toggle)) => Some(panel.on),
            (FlyoutKind::Redact { emails, .. }, ControlId::RedactEmails) => Some(emails),
            (FlyoutKind::Redact { phones, .. }, ControlId::RedactPhones) => Some(phones),
            _ => None,
        }
    }

    /// Turns the switch row `id` over, as a click on it does, and returns whether it is on
    /// now; `None`, and nothing changes, when `id` is not one of this flyout's switch rows.
    pub fn toggle(&mut self, id: ControlId) -> Option<bool> {
        let on = match (&mut self.kind, id) {
            (FlyoutKind::Redact { emails, .. }, ControlId::RedactEmails) => emails,
            (FlyoutKind::Redact { phones, .. }, ControlId::RedactPhones) => phones,
            _ => return None,
        };
        *on = !*on;
        Some(*on)
    }

    /// What the flyout's slider sets: "Blur intensity" in the blur flyout, the zoom in the
    /// zoom flyout, else the thickness.
    pub fn slider_id(&self) -> ControlId {
        match self.kind {
            FlyoutKind::Blur => ControlId::BlurStrength,
            FlyoutKind::Zoom => ControlId::ZoomLevel,
            _ => ControlId::Thickness,
        }
    }

    /// The zoom flyout shows the zoom `percent`, its slider at `position` (0, "Best fit",
    /// to [`ZOOM_SLIDER_END`], "Maximum zoom"); other flyouts stay as they are.
    pub fn set_zoom(&mut self, position: f32, percent: u32) {
        if self.kind != FlyoutKind::Zoom {
            return;
        }
        if let Some(s) = &mut self.slider {
            s.set_value(position);
        }
        self.zoom_percent = Some(percent);
    }
}

// Sizes in DIPs.
const PAD: f32 = 16.0;
const SWATCH: f32 = 24.0;
const SWATCH_GAP: f32 = 8.0;
const COLUMNS: usize = 6;
const TITLE: f32 = 20.0;
const TITLE_GAP: f32 = 8.0;
const SECTION_GAP: f32 = 16.0;
const SLIDER_ROW: f32 = 32.0;
/// The zoom slider's end captions: their line, and the gap from the thumb.
const CAPTION: f32 = 16.0;
const CAPTION_GAP: f32 = 4.0;
/// The zoom slider's positions: 0 is "Best fit", this is "Maximum zoom" (the editor maps
/// them to zoom factors on a ratio scale).
pub const ZOOM_SLIDER_END: f32 = 100.0;
const THUMB: f32 = 20.0;
const TRACK: f32 = 4.0;
const SHAPES_TRACK: f32 = 40.0;
/// The width of one of the blur flyout's looks: "Black box" (59 DIPs in Segoe UI at 14),
/// its icon and the gap between them, with room either side.
const BLUR_LOOK: f32 = 100.0;
const COLOR_ROW: f32 = 32.0;
const COLOR_BUTTON: f32 = 120.0;
const ERASE_BUTTON: f32 = 32.0;
const ITEM: f32 = 36.0;
const ITEM_GAP: f32 = 2.0;
const MENU_PAD: f32 = 4.0;
const MENU_WIDTH: f32 = 200.0;
/// Space between the button and its flyout.
const OFFSET: f32 = 4.0;
/// The least space between a flyout or menu and the edges it is kept inside (the window's,
/// the monitor's): the command row's own margin, so a menu under its last button lines up
/// with it.
pub const EDGE_MARGIN: f32 = 8.0;
/// The thickness ranges, in picture pixels.
const PEN_RANGE: (f32, f32) = (1.0, 12.0);
const HIGHLIGHTER_RANGE: (f32, f32) = (8.0, 40.0);
const SHAPE_RANGE: (f32, f32) = (1.0, 12.0);
/// A switch row: its height and the space between two, how far it reaches past the
/// flyout's content on each side (its hover fill), and the WinUI ToggleSwitch in it
/// ([`paint_switch`]).
const SWITCH_ROW: f32 = 32.0;
const SWITCH_GAP: f32 = 4.0;
const SWITCH_REACH: f32 = 8.0;
const SWITCH_TRACK: (f32, f32) = SWITCH_TRACK_DIP;
/// The reminder under "Remove all redactions": the space above it and its two lines.
// TODO(F8 observe): where Snipping Tool shows `OcrExtractionDisclaimerLabel`.
const WARNING_GAP: f32 = 12.0;
const WARNING_LINE: f32 = 16.0;
/// The index of No fill among the swatches.
pub(crate) const TRANSPARENT_INDEX: u8 = 30;

/// The flyout of `kind` below `anchor` (a toolbar button), centred on it and kept inside
/// `bounds`; above the anchor when it does not fit below.
pub fn flyout(
    kind: FlyoutKind,
    anchor: Rect,
    bounds: Rect,
    scale_percent: u32,
    style: &Style,
) -> Flyout {
    let mut layout = PanelLayout::default();
    layout.resize(bounds.width() as i32, scale_percent);
    layout.flyout(kind, anchor, bounds, scale_percent, style)
}

fn layout_flyout(
    kind: FlyoutKind,
    anchor: Rect,
    bounds: Rect,
    scale_percent: u32,
    style: &Style,
    narrow: bool,
) -> Flyout {
    let px = |dip: f32| dip_to_px(dip, scale_percent);
    let width = px(2.0 * PAD) + px(COLUMNS as f32 * SWATCH + (COLUMNS - 1) as f32 * SWATCH_GAP);
    let inner = width - 2 * px(PAD);
    let mut f = Flyout {
        kind,
        rect: Rect::default(),
        controls: Vec::new(),
        swatches: Vec::new(),
        slider: None,
        zoom_percent: None,
        scale_percent,
        style: *style,
        below: true,
    };
    let mut y = px(PAD);
    match kind {
        FlyoutKind::Spotlight(panel) => panel.layout(&mut f, bounds, narrow),
        FlyoutKind::Frame(panel) => panel.layout(&mut f, bounds, narrow),
        FlyoutKind::Caption(bar) => {
            f.format_row(bar, bounds.right - bounds.left - 2 * px(EDGE_MARGIN))
        }
        FlyoutKind::Pen | FlyoutKind::Highlighter => {
            let ((color, width_now), range) = if kind == FlyoutKind::Pen {
                (style.pen, PEN_RANGE)
            } else {
                (style.highlighter, HIGHLIGHTER_RANGE)
            };
            y += px(TITLE + TITLE_GAP);
            y = f.grid(y, Some(color), false, px);
            y += px(SECTION_GAP + TITLE);
            f.slider(y, inner, range, width_now, px);
            y += px(SLIDER_ROW + PAD);
            f.rect = sized(width, y);
        }
        FlyoutKind::OutlineColors | FlyoutKind::FillColors => {
            let fill = kind == FlyoutKind::FillColors;
            let current = if fill {
                style.shape_fill
            } else {
                Some(style.shape_outline.0)
            };
            y += px(TITLE + TITLE_GAP);
            y = f.grid(y, current, fill, px);
            f.rect = sized(width, y + px(PAD));
        }
        FlyoutKind::Shapes(current) => {
            let shapes = [
                (ControlId::ShapeRectangle, ShapeKind::Rectangle),
                (ControlId::ShapeOval, ShapeKind::Oval),
                (ControlId::ShapeLine, ShapeKind::Line),
                (ControlId::ShapeArrow, ShapeKind::Arrow),
            ];
            let pad = px(2.0);
            let each = (inner - 2 * pad - 3 * pad) / 4;
            for (i, (id, shape)) in shapes.into_iter().enumerate() {
                let left = px(PAD) + pad + i as i32 * (each + pad);
                let mut c = new_control(id, checked_if(shape == current));
                c.rect = Rect {
                    left,
                    top: y + pad,
                    right: left + each,
                    bottom: y + px(SHAPES_TRACK) - pad,
                };
                f.controls.push(c);
            }
            y += px(SHAPES_TRACK + SECTION_GAP);
            for id in [ControlId::OutlineColor, ControlId::FillColor] {
                let mut c = new_control(id, ControlState::Normal);
                c.rect = Rect {
                    left: width - px(PAD) - px(COLOR_BUTTON),
                    top: y,
                    right: width - px(PAD),
                    bottom: y + px(COLOR_ROW),
                };
                f.controls.push(c);
                y += px(COLOR_ROW + TITLE_GAP);
            }
            y += px(SECTION_GAP - TITLE_GAP + TITLE);
            f.slider(y, inner, SHAPE_RANGE, style.shape_outline.1, px);
            y += px(SLIDER_ROW + PAD);
            f.rect = sized(width, y);
        }
        FlyoutKind::Blur => {
            // The three looks on a track, as the shapes, then "Blur intensity" (the
            // current look's own strength) unless a black box, which has none. Wider than
            // the other flyouts so that each look holds its icon and name.
            let pad = px(2.0);
            let each = px(BLUR_LOOK);
            let width = px(2.0 * PAD) + 3 * each + 4 * pad;
            let inner = width - 2 * px(PAD);
            for (i, (id, look)) in [
                (ControlId::BlurLookBlur, BlurToolLook::Blur),
                (ControlId::BlurLookPixelate, BlurToolLook::Pixelate),
                (ControlId::BlurLookBlackBox, BlurToolLook::BlackBox),
            ]
            .into_iter()
            .enumerate()
            {
                let left = px(PAD) + pad + i as i32 * (each + pad);
                let mut c = new_control(id, checked_if(look == style.blur.look));
                c.rect = Rect {
                    left,
                    top: y + pad,
                    right: left + each,
                    bottom: y + px(SHAPES_TRACK) - pad,
                };
                f.controls.push(c);
            }
            y += px(SHAPES_TRACK);
            if let Some(strength) = style.blur.strength() {
                y += px(SECTION_GAP + TITLE);
                let range = (
                    f32::from(*BLUR_STRENGTHS.start()),
                    f32::from(*BLUR_STRENGTHS.end()),
                );
                f.slider(y, inner, range, f32::from(strength), px);
                y += px(SLIDER_ROW);
            }
            y += px(PAD);
            f.rect = sized(width, y);
        }
        FlyoutKind::Eraser => {
            let mut c = new_control(ControlId::EraseAll, ControlState::Normal);
            c.rect = Rect {
                left: px(PAD),
                top: y,
                right: width - px(PAD),
                bottom: y + px(ERASE_BUTTON),
            };
            f.controls.push(c);
            f.rect = sized(width, y + px(ERASE_BUTTON + PAD));
        }
        FlyoutKind::Redact { .. } => {
            let reach = px(SWITCH_REACH);
            for (i, id) in [ControlId::RedactEmails, ControlId::RedactPhones]
                .into_iter()
                .enumerate()
            {
                if i > 0 {
                    y += px(SWITCH_GAP);
                }
                let mut c = new_control(id, ControlState::Normal);
                c.rect = Rect {
                    left: px(PAD) - reach,
                    top: y,
                    right: width - px(PAD) + reach,
                    bottom: y + px(SWITCH_ROW),
                };
                f.controls.push(c);
                y += px(SWITCH_ROW);
            }
            y += px(SECTION_GAP);
            let mut c = new_control(ControlId::RemoveAllRedactions, ControlState::Normal);
            c.rect = Rect {
                left: px(PAD),
                top: y,
                right: width - px(PAD),
                bottom: y + px(ERASE_BUTTON),
            };
            f.controls.push(c);
            y += px(ERASE_BUTTON + WARNING_GAP + 2.0 * WARNING_LINE + PAD);
            f.rect = sized(width, y);
        }
        FlyoutKind::Zoom
        | FlyoutKind::More { .. }
        | FlyoutKind::Context { .. }
        | FlyoutKind::CaptionMenu { .. }
        | FlyoutKind::TextMenu(_) => {
            let ids: Vec<(ControlId, bool)> = match kind {
                FlyoutKind::Zoom => vec![
                    (ControlId::ZoomIn, true),
                    (ControlId::ZoomOut, true),
                    (ControlId::ZoomFit, true),
                    (ControlId::ZoomActual, true),
                ],
                FlyoutKind::More { save, pin } => {
                    let mut ids = Vec::with_capacity(4);
                    if save {
                        ids.push((ControlId::MoreSave, true));
                    }
                    if pin {
                        ids.push((ControlId::MorePin, true));
                    }
                    ids.extend([
                        (ControlId::MoreFolder, true),
                        (ControlId::MoreSettings, true),
                    ]);
                    ids
                }
                FlyoutKind::Context { delete, undo, redo } => {
                    let mut ids = vec![
                        (ControlId::MenuCopy, true),
                        (ControlId::MenuCopyPngFile, true),
                        (ControlId::MenuSaveAs, true),
                    ];
                    if delete {
                        ids.push((ControlId::MenuDelete, true));
                    }
                    ids.extend([(ControlId::MenuUndo, undo), (ControlId::MenuRedo, redo)]);
                    ids
                }
                FlyoutKind::CaptionMenu {
                    frame: true,
                    rotated,
                    forward,
                    backward,
                    ..
                } => [
                    (CaptionCommand::Edit, true),
                    (CaptionCommand::Duplicate, true),
                    (CaptionCommand::Forward, forward),
                    (CaptionCommand::Backward, backward),
                    (CaptionCommand::ResetRotation, rotated),
                    (CaptionCommand::Delete, true),
                ]
                .map(|(command, enabled)| (ControlId::CaptionCommand(command), enabled))
                .to_vec(),
                FlyoutKind::CaptionMenu {
                    frame: false,
                    selection,
                    undo,
                    redo,
                    ..
                } => [
                    (CaptionCommand::Undo, undo),
                    (CaptionCommand::Redo, redo),
                    (CaptionCommand::Cut, selection),
                    (CaptionCommand::Copy, selection),
                    (CaptionCommand::Paste, true),
                    (CaptionCommand::SelectAll, true),
                    (CaptionCommand::ClearFormatting, true),
                ]
                .map(|(command, enabled)| (ControlId::CaptionCommand(command), enabled))
                .to_vec(),
                FlyoutKind::TextMenu(over) => over
                    .items()
                    .iter()
                    .map(|&i| (ControlId::TextMenu(i), true))
                    .collect(),
                // The other kinds are laid out above.
                _ => Vec::new(),
            };
            // The menus with keys are wider, so each label keeps its room before them.
            let w = px(match kind {
                FlyoutKind::More { .. } => menu::MORE_WIDTH,
                // Copy as PNG file has three keys, as in the tray.
                FlyoutKind::Context { .. } => menu::COMMAND_WIDTH,
                FlyoutKind::CaptionMenu { .. } | FlyoutKind::TextMenu(_) => menu::CONTEXT_WIDTH,
                _ => MENU_WIDTH,
            });
            let mut y = px(MENU_PAD);
            if kind == FlyoutKind::Zoom {
                y = f.zoom_slider(w, px);
            }
            f.controls.reserve(ids.len());
            for (i, (id, enabled)) in ids.into_iter().enumerate() {
                if i > 0 {
                    y += px(ITEM_GAP);
                }
                let state = if enabled {
                    ControlState::Normal
                } else {
                    ControlState::Disabled
                };
                let mut c = new_control(id, state);
                c.rect = Rect {
                    left: px(MENU_PAD),
                    top: y,
                    right: w - px(MENU_PAD),
                    bottom: y + px(ITEM),
                };
                f.controls.push(c);
                y += px(ITEM);
            }
            f.rect = sized(w, y + px(MENU_PAD));
        }
    }
    let size = (f.rect.right - f.rect.left, f.rect.bottom - f.rect.top);
    let at = if matches!(kind, FlyoutKind::Frame(_) | FlyoutKind::Spotlight(_)) {
        Point {
            x: (bounds.right - px(12.) - size.0).max(bounds.left),
            y: (anchor.bottom + px(12.))
                .min(bounds.bottom - px(8.) - size.1)
                .max(bounds.top),
        }
    } else if matches!(
        kind,
        FlyoutKind::Context { .. } | FlyoutKind::CaptionMenu { .. } | FlyoutKind::TextMenu(_)
    ) {
        // At the pointer: the anchor is its pixel's top-left corner.
        let corner = Rect {
            right: anchor.left,
            bottom: anchor.top,
            ..anchor
        };
        place(size, corner, bounds, 0, px(EDGE_MARGIN), Across::Start)
    } else {
        place(
            size,
            anchor,
            bounds,
            px(OFFSET),
            px(EDGE_MARGIN),
            Across::Centred,
        )
    };
    f.below = at.y >= anchor.top;
    if !f.below && matches!(kind, FlyoutKind::Caption(_)) {
        f.expand_above();
    }
    f.translate(at.x, at.y)
}

/// How a flyout lines up with its anchor across.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Across {
    /// Centred on it (a button's flyout).
    Centred,
    /// Its left edge at the anchor's, or its right edge there when it has no room that way
    /// (a menu at the pointer).
    Start,
}

/// Where a flyout of `size` (width, height) goes by `anchor`, inside `bounds` (the
/// window's client area, or the monitor), one rule for every flyout and menu, WinUI's
/// (`FlyoutBase` placement: the preferred side, else the opposite one, else kept inside):
/// `gap` below the anchor when it fits there `margin` short of the bounds' edge, else as
/// far above it when it fits there, else on the side with more room, moved in until it
/// fits. Across, as `across` lines it up, then moved in to stay `margin` from the sides.
/// Wherever it cannot keep its margins it is centred in the bounds, and wherever it is
/// larger than they are its top-left corner stays inside them.
/// Whether `id` is a segment of a flyout's segmented control (the shapes, the blur looks):
/// one raised thumb glides between them ([`crate::segment_glide`]).
pub(crate) fn is_segment(id: ControlId) -> bool {
    matches!(
        id,
        ControlId::FrameItem(FrameItem::Look(_))
            | ControlId::ShapeRectangle
            | ControlId::ShapeOval
            | ControlId::ShapeLine
            | ControlId::ShapeArrow
            | ControlId::BlurLookBlur
            | ControlId::BlurLookPixelate
            | ControlId::BlurLookBlackBox
    )
}

pub(crate) fn place(
    size: (i32, i32),
    anchor: Rect,
    bounds: Rect,
    gap: i32,
    margin: i32,
    across: Across,
) -> Point {
    let (w, h) = size;
    let x = match across {
        Across::Centred => (anchor.left + anchor.right) / 2 - w / 2,
        Across::Start if anchor.left + w <= bounds.right - margin => anchor.left,
        Across::Start => anchor.right - w,
    };
    let below = anchor.bottom + gap;
    let above = anchor.top - gap - h;
    let y = if below + h <= bounds.bottom - margin {
        below
    } else if above >= bounds.top + margin {
        above
    } else if bounds.bottom - anchor.bottom >= anchor.top - bounds.top {
        below
    } else {
        above
    };
    Point {
        x: keep_inside(x, w, bounds.left, bounds.right, margin),
        y: keep_inside(y, h, bounds.top, bounds.bottom, margin),
    }
}

/// `at`, the start of a span `len` long, moved to lie inside `lo..hi` `margin` from both
/// ends; centred there when that leaves no room, at `lo` when it is longer than the span.
fn keep_inside(at: i32, len: i32, lo: i32, hi: i32, margin: i32) -> i32 {
    let room = hi - lo;
    if len + 2 * margin <= room {
        at.clamp(lo + margin, hi - margin - len)
    } else if len <= room {
        lo + (room - len) / 2
    } else {
        lo
    }
}

fn checked_if(on: bool) -> ControlState {
    if on {
        ControlState::Checked
    } else {
        ControlState::Normal
    }
}

fn sized(w: i32, h: i32) -> Rect {
    Rect {
        left: 0,
        top: 0,
        right: w,
        bottom: h,
    }
}

impl Flyout {
    /// Lays out the swatch grid from `y`; returns its bottom. `with_transparent` adds
    /// No fill last. The swatch of `current` (alpha aside; `None` is No fill) is
    /// checked.
    fn grid(
        &mut self,
        y: i32,
        current: Option<Color>,
        with_transparent: bool,
        px: impl Fn(f32) -> i32,
    ) -> i32 {
        let mut entries: Vec<(u8, Color)> = PALETTE
            .iter()
            .enumerate()
            .map(|(i, n)| (i as u8, n.color))
            .collect();
        if with_transparent {
            entries.push((TRANSPARENT_INDEX, TRANSPARENT.color));
        }
        let (size, gap) = (px(SWATCH), px(SWATCH_GAP));
        let mut bottom = y;
        for (n, (i, color)) in entries.into_iter().enumerate() {
            let (row, col) = (n / COLUMNS, n % COLUMNS);
            let left = px(PAD) + col as i32 * (size + gap);
            let top = y + row as i32 * (size + gap);
            let r = Rect {
                left,
                top,
                right: left + size,
                bottom: top + size,
            };
            let is_current = match current {
                Some(c) => i != TRANSPARENT_INDEX && (c.r, c.g, c.b) == (color.r, color.g, color.b),
                None => i == TRANSPARENT_INDEX,
            };
            let mut c = new_control(ControlId::Swatch(i), checked_if(is_current));
            c.rect = r;
            self.controls.push(c);
            self.swatches.push((ControlId::Swatch(i), color, r));
            bottom = r.bottom;
        }
        bottom
    }

    /// The flyout's slider in the row starting at `y`, across `inner` pixels. Its row is a
    /// control ([`Flyout::slider_id`]), after the ones laid out before it, so the keyboard
    /// can reach it; the focus ring goes round the thumb's height across the row, clear of
    /// the label above.
    fn slider(
        &mut self,
        y: i32,
        inner: i32,
        (min, max): (f32, f32),
        value: f32,
        px: impl Fn(f32) -> i32,
    ) {
        let half = px(THUMB) / 2;
        let cy = y + px(SLIDER_ROW) / 2;
        let track = Rect {
            left: px(PAD) + half,
            top: cy - px(TRACK) / 2,
            right: px(PAD) + inner - half,
            bottom: cy - px(TRACK) / 2 + px(TRACK),
        };
        self.slider = Some(Slider::new(track, px(THUMB), min, max, value));
        let top = y + px((SLIDER_ROW - THUMB) / 2.0);
        let mut c = new_control(self.slider_id(), ControlState::Normal);
        c.rect = Rect {
            left: px(PAD),
            top,
            right: px(PAD) + inner,
            bottom: top + px(THUMB),
        };
        self.controls.push(c);
    }

    /// The zoom flyout's slider over its items, in a flyout `width` pixels wide: the
    /// "Zoom" label with the zoom at the right, the slider at "Best fit" until
    /// [`Flyout::set_zoom`], and its ends' captions under it. Returns where the items
    /// start.
    fn zoom_slider(&mut self, width: i32, px: impl Fn(f32) -> i32) -> i32 {
        let y = px(PAD + TITLE - (SLIDER_ROW - THUMB) / 2.0);
        let inner = width - 2 * px(PAD);
        self.slider(y, inner, (0.0, ZOOM_SLIDER_END), 0.0, &px);
        let top = y + px((SLIDER_ROW - THUMB) / 2.0);
        self.zoom_percent = Some(100);
        top + px(THUMB) + px(CAPTION_GAP + CAPTION + TITLE_GAP)
    }

    /// Prefer the pointer, then the opposite side of it. Near an edge,
    /// slide just far enough to clear the visible toolbars.
    pub fn avoid_controls(&mut self, p: Point, bounds: Rect, rows: &[Rect]) {
        let start = self.rect;
        if rows.iter().all(|r| r.intersect(&start).is_none()) {
            return;
        }
        let w = start.width() as i32;
        let h = start.height() as i32;
        let margin = dip_to_px(EDGE_MARGIN, self.scale_percent);
        let gap = dip_to_px(super::paint::SHADOW_REACH_DIP, self.scale_percent);
        let mut best = start;
        let mut score = (u64::MAX, u32::MAX);
        let mut consider = |x, y| {
            let x = keep_inside(x, w, bounds.left, bounds.right, margin);
            let y = keep_inside(y, h, bounds.top, bounds.bottom, margin);
            let r = start.translate(x - start.left, y - start.top);
            let overlap = rows
                .iter()
                .filter_map(|row| row.intersect(&r))
                .map(|part| u64::from(part.width()) * u64::from(part.height()))
                .sum::<u64>();
            // Stay near a menu corner so opening it never aims straight
            // at a command in the middle when an edge would work.
            let distance = p.x.abs_diff(r.left).min(p.x.abs_diff(r.right))
                + p.y.abs_diff(r.top).min(p.y.abs_diff(r.bottom));
            if (overlap, distance) < score {
                score = (overlap, distance);
                best = r;
            }
        };
        consider(start.left, start.top);
        for x in [p.x, p.x - w] {
            for y in [p.y, p.y - h] {
                consider(x, y);
            }
        }
        for r in rows.iter().filter(|r| r.intersect(&bounds).is_some()) {
            let gx = gap.min((r.left - bounds.left - margin - w).max(0));
            let gy = gap.min((r.top - bounds.top - margin - h).max(0));
            let right = gap.min((bounds.right - margin - r.right - w).max(0));
            let bottom = gap.min((bounds.bottom - margin - r.bottom - h).max(0));
            for x in [p.x, p.x - w] {
                consider(x, r.top - gy - h);
                consider(x, r.bottom + bottom);
            }
            for y in [p.y, p.y - h] {
                consider(r.left - gx - w, y);
                consider(r.right + right, y);
            }
        }
        self.below = best.top >= p.y;
        self.shift_by(best.left - start.left, best.top - start.top);
    }

    fn translate(mut self, dx: i32, dy: i32) -> Flyout {
        self.shift_by(dx, dy);
        self
    }

    fn shift_by(&mut self, dx: i32, dy: i32) {
        self.rect = self.rect.translate(dx, dy);
        for c in &mut self.controls {
            c.rect = c.rect.translate(dx, dy);
        }
        for (_, _, r) in &mut self.swatches {
            *r = r.translate(dx, dy);
        }
        if let Some(s) = &mut self.slider {
            s.track = s.track.translate(dx, dy);
            s.thumb = s.thumb.translate(dx, dy);
        }
    }
}

/// Paints `f`, opaque, at `motion`; `focus` gets the keyboard focus rectangle. Its shadow is
/// made again each time: windows that paint a flyout often use [`paint_flyout_with`].
pub fn paint_flyout(
    p: &mut Painter<'_>,
    f: &Flyout,
    dark: bool,
    accent: [u8; 4],
    focus: Option<ControlId>,
    motion: &Motion,
) {
    paint_flyout_with(p, f, dark, accent, focus, motion, &Backdrop::new(0.0), None);
}

/// What lies under a flyout in a window's own content, for its acrylic: `image`, its
/// top-left pixel at `origin` in the painter's coordinates.
#[derive(Clone, Copy)]
pub struct Behind<'a> {
    /// The picture under the flyout (at least where it is, and round it by the blur).
    pub image: &'a Image,
    /// Where its top-left pixel is.
    pub origin: Point,
}

/// [`paint_flyout`], keeping its shadow in `backdrop` between frames: acrylic over
/// `behind` (Windows' "Transparency effects" on), its blurred backdrop kept in `backdrop`
/// for as long as the flyout stays where it is and `behind` is the same picture; opaque
/// without. While it opens or closes (`motion.flyout_reveal`, `flyout_slide`), it fades and slides
/// [`FLYOUT_SLIDE_DIP`] from the toolbar's side, as WinUI's menu flyouts open; hit-testing
/// uses where it ends.
#[allow(clippy::too_many_arguments, reason = "one flyout's full description")]
pub fn paint_flyout_with(
    p: &mut Painter<'_>,
    f: &Flyout,
    dark: bool,
    accent: [u8; 4],
    focus: Option<ControlId>,
    motion: &Motion,
    backdrop: &Backdrop,
    behind: Option<Behind<'_>>,
) {
    let under = behind.map(|b| Under {
        image: b.image,
        origin: b.origin,
        backdrop,
        dim: 0.0,
        hole: &[],
    });
    paint_flyout_in(p, f, dark, accent, focus, motion, backdrop, under.as_ref());
}

/// [`paint_flyout_with`] over `under`, the overlay's frozen screen with its dim.
#[allow(clippy::too_many_arguments, reason = "one flyout's full description")]
pub(crate) fn paint_flyout_in(
    p: &mut Painter<'_>,
    f: &Flyout,
    dark: bool,
    accent: [u8; 4],
    focus: Option<ControlId>,
    motion: &Motion,
    backdrop: &Backdrop,
    under: Option<&Under<'_>>,
) {
    let resized = f.resizing_frame(motion);
    let f = resized.as_ref().unwrap_or(f);
    let paint = |p: &mut Painter<'_>| {
        FlyoutPainting {
            f,
            dark,
            accent: crate::contrast::accent(accent),
            focus,
            motion,
            backdrop,
            under,
        }
        .paint(p)
    };
    match motion.flyout_parts() {
        Some((opacity, slide)) => {
            let opacity = opacity.clamp(0.0, 1.0);
            if opacity <= 0.0 {
                return;
            }
            let dy = flyout_offset(f, slide);
            let bounds = RectF::from(f.rect).grow(dip_to_px(48.0, f.scale_percent) as f32);
            p.translate(0.0, dy, |p| p.opacity_within(bounds, opacity, paint));
        }
        None => paint(p),
    }
}

/// How far `f` is from where it ends, down, at `t` (0.0 to 1.0) into its opening, in whole
/// pixels (its text is never resampled between two): it comes from the toolbar's side, so
/// it starts above its place when it opens below the toolbar, below it when it opens
/// above. Its slide lands ([`crate::FLYOUT`]), so whole pixels take no late last step.
pub fn flyout_offset(f: &Flyout, t: f32) -> f32 {
    let slide = dip_to_px(FLYOUT_SLIDE_DIP, f.scale_percent) as f32;
    let away = ((1.0 - t.clamp(0.0, 1.0)) * slide).round();
    if f.below { -away } else { away }
}

/// A slider thumb's accent centre radius of `dip` DIPs in pixels at `scale`: whole pixels
/// at a whole number of DIPs (its resting sizes), exact while it grows or shrinks.
pub(crate) fn thumb_centre_px(dip: f32, scale: u32) -> f32 {
    if (dip - dip.round()).abs() < 1e-4 {
        dip_to_px(dip.round(), scale) as f32
    } else {
        dip * scale as f32 / 100.0
    }
}

/// The parts of slider `s` to paint, its thumb's accent centre `inner` pixels across in
/// radius.
pub(crate) fn slider_parts(s: &Slider, inner: f32) -> SliderParts {
    let thumb = RectF::from(s.thumb);
    SliderParts {
        track: RectF::from(s.track),
        x: s.x_of(s.value) as f32,
        centre: PointF {
            x: (thumb.left + thumb.right) / 2.0,
            y: (thumb.top + thumb.bottom) / 2.0,
        },
        outer: (thumb.right - thumb.left) / 2.0,
        inner,
    }
}

struct FlyoutPainting<'f> {
    f: &'f Flyout,
    dark: bool,
    accent: [u8; 4],
    focus: Option<ControlId>,
    /// Its rows' and swatches' blends and its knobs' slides ([`crate::FlyoutLooks`]).
    motion: &'f Motion,
    backdrop: &'f Backdrop,
    under: Option<&'f Under<'f>>,
}

impl FlyoutPainting<'_> {
    fn px(&self, dip: f32) -> f32 {
        dip_to_px(dip, self.f.scale_percent) as f32
    }

    fn text(&self, size: f32, weight: u16, align: TextAlign) -> TextStyle {
        TextStyle {
            family: UI_FONT,
            size: self.px(size),
            weight,
            align,
        }
    }

    fn paint(&self, p: &mut Painter<'_>) {
        let (f, t) = (self.f, theme(self.dark));
        panel(
            p,
            f.rect,
            f.scale_percent,
            self.dark,
            8.0,
            self.backdrop,
            self.under,
        );
        let r = RectF::from(f.rect);
        let inner = RectF {
            left: r.left + self.px(PAD),
            right: r.right - self.px(PAD),
            ..r
        };
        let strong = self.text(14.0, 600, TextAlign::Start);
        let body = self.text(14.0, 400, TextAlign::Start);
        let value = self.text(14.0, 400, TextAlign::End);
        let row = |top: f32, h: f32| RectF {
            top,
            bottom: top + self.px(h),
            ..inner
        };
        let first = r.top + self.px(PAD);
        match f.kind {
            FlyoutKind::Spotlight(panel) => self.spot_panel(p, panel),
            FlyoutKind::Frame(panel) => self.frame_panel(p, panel),
            FlyoutKind::Caption(bar) => self.format_row(p, bar),
            FlyoutKind::Pen | FlyoutKind::Highlighter => {
                p.text("Colours", row(first, TITLE), &strong, t.icon);
                self.swatches(p);
                self.thickness(p, &body, &value);
            }
            FlyoutKind::OutlineColors => {
                p.text("Outline", row(first, TITLE), &strong, t.icon);
                self.swatches(p);
            }
            FlyoutKind::FillColors => {
                p.text("Fill", row(first, TITLE), &strong, t.icon);
                self.swatches(p);
            }
            FlyoutKind::Blur => {
                self.looks(p);
                // With Pixelate the slider sets the blocks' size (snip's own string); the
                // label cross-fades as the look's segment does.
                let pixelate = f
                    .controls
                    .iter()
                    .find(|c| c.id == ControlId::BlurLookPixelate)
                    .map_or(0.0, |c| self.weight(c, |s| s == ControlState::Checked));
                let labels = [("Pixel size", pixelate), ("Blur intensity", 1.0 - pixelate)];
                let shown = self.f.slider.map_or(0, |s| s.value.round() as i32);
                self.slider_with(p, &labels, &shown.to_string(), &body, &value);
            }
            FlyoutKind::Shapes(_) => {
                self.shapes(p);
                for c in &f.controls {
                    if matches!(c.id, ControlId::OutlineColor | ControlId::FillColor) {
                        let label = RectF {
                            top: c.rect.top as f32,
                            bottom: c.rect.bottom as f32,
                            ..inner
                        };
                        p.text(c.tooltip, label, &body, t.icon);
                        self.color_button(p, c);
                    }
                }
                self.thickness(p, &body, &value);
            }
            FlyoutKind::Eraser => {
                for c in &f.controls {
                    self.text_button(p, c);
                }
            }
            FlyoutKind::Zoom => {
                if let Some(percent) = f.zoom_percent {
                    self.slider(p, "Zoom", &format!("{percent}%"), &body, &value);
                    self.zoom_ends(p);
                }
                for c in &f.controls {
                    if c.id != ControlId::ZoomLevel {
                        self.item(p, c);
                    }
                }
            }
            FlyoutKind::More { .. }
            | FlyoutKind::Context { .. }
            | FlyoutKind::CaptionMenu { .. }
            | FlyoutKind::TextMenu(_) => {
                for c in &f.controls {
                    self.item(p, c);
                }
            }
            FlyoutKind::Redact { .. } => {
                let mut bottom = r.top;
                for c in &f.controls {
                    match f.switch(c.id) {
                        Some(on) => self.switch_row(p, c, on),
                        None => self.text_button(p, c),
                    }
                    bottom = bottom.max(c.rect.bottom as f32);
                }
                let warning = row(bottom + self.px(WARNING_GAP), 2.0 * WARNING_LINE);
                p.text_lines(
                    REDACT_WARNING,
                    warning,
                    &self.text(12.0, 400, TextAlign::Start),
                    t.icon_secondary,
                    2,
                );
            }
        }
    }

    fn fill_for(&self, state: ControlState) -> [u8; 4] {
        let t = theme(self.dark);
        match state {
            ControlState::Hovered => t.hover,
            ControlState::Pressed => t.pressed,
            _ => [0, 0, 0, 0],
        }
    }

    /// `ink` of a part of `c` over its hover or press fill: in a contrast theme, turning
    /// to HighlightText as the Highlight fill comes in.
    fn on_fill(&self, c: &Control, ink: [u8; 4]) -> [u8; 4] {
        match theme(self.dark).contrast {
            None => ink,
            Some(hc) => {
                let lit = self.weight(c, |s| {
                    matches!(s, ControlState::Hovered | ControlState::Pressed)
                });
                mix(ink, hc.highlight_text, lit)
            }
        }
    }

    /// The look `c` blends from and how far the blend is; its own look, settled.
    fn blend_of(&self, c: &Control) -> (ControlState, f32) {
        self.motion
            .flyout_blend(c.id)
            .map_or((c.state, 1.0), |b| (b.from, b.t))
    }

    /// `c`'s hover or press fill now: lit at once, fading out ([`crate::ROW_FADE`]).
    fn fill(&self, c: &Control) -> [u8; 4] {
        let (from, t) = self.blend_of(c);
        mix(self.fill_for(from), self.fill_for(c.state), t)
    }

    /// How much `c` looks in a state `of` picks now, 0.0 to 1.0: its share of the blend.
    fn weight(&self, c: &Control, of: fn(ControlState) -> bool) -> f32 {
        let (from, t) = self.blend_of(c);
        let w = |s: ControlState| if of(s) { 1.0 } else { 0.0 };
        w(from) + (w(c.state) - w(from)) * t
    }

    /// A checked segment's raised look (the shapes', the blur looks') at `w`, 0.0 to 1.0.
    fn raised(&self, p: &mut Painter<'_>, r: RectF, radius: f32, w: f32) {
        if w <= 0.0 {
            return;
        }
        let t = theme(self.dark);
        p.fill_round_rect(r, radius, fade(t.raised, w));
        if let Some(edge) = t.raised_edge {
            let e = self.px(1.0).max(1.0);
            p.stroke_round_rect(r.grow(-e / 2.0), radius - e / 2.0, e, fade(edge, w));
        }
    }

    /// The bars' focus visual round `c` when it has the keyboard focus.
    fn focus_ring(&self, p: &mut Painter<'_>, c: &Control, radius: f32) {
        if self.focus == Some(c.id) {
            let r = RectF::from(c.rect);
            focus_ring_around(p, r, radius, self.f.scale_percent, self.dark);
        }
    }

    fn swatches(&self, p: &mut Painter<'_>) {
        let t = theme(self.dark);
        let ring = self.px(2.0);
        for c in &self.f.controls {
            let ControlId::Swatch(i) = c.id else { continue };
            let Some((_, color, r)) = self.f.swatches.iter().find(|(id, _, _)| *id == c.id) else {
                continue;
            };
            let r = RectF::from(*r);
            let centre = PointF {
                x: (r.left + r.right) / 2.0,
                y: (r.top + r.bottom) / 2.0,
            };
            let rad = (r.right - r.left) / 2.0;
            let edge = self.px(1.0).max(1.0);
            if i == TRANSPARENT_INDEX {
                self.no_fill_sign(p, centre, rad);
            } else {
                p.fill_ellipse(centre, rad, rad, [color.b, color.g, color.r, 0xff]);
            }
            p.stroke_ellipse(
                centre,
                rad - edge / 2.0,
                rad - edge / 2.0,
                edge,
                t.divider_strong,
            );
            // The ring fades between the accent (chosen), the secondary ink (hovered) and
            // none ([`crate::RING_FADE`]); the check fades with it.
            let ring_for = |s: ControlState| match s {
                ControlState::Checked => self.accent,
                ControlState::Hovered => t.icon_secondary,
                _ => [0, 0, 0, 0],
            };
            let (from, k) = self.blend_of(c);
            let ring_color = mix(ring_for(from), ring_for(c.state), k);
            if ring_color[3] > 0 {
                p.stroke_ellipse(centre, rad + ring, rad + ring, ring, ring_color);
            }
            let checked = self.weight(c, |s| s == ControlState::Checked);
            if checked > 0.0 {
                let light =
                    u32::from(color.r) * 299 + u32::from(color.g) * 587 + u32::from(color.b) * 114
                        > 150_000;
                // No fill shows the flyout under it: the check takes the flyout's ink.
                let check = if i == TRANSPARENT_INDEX {
                    t.icon
                } else if light {
                    [0, 0, 0, 0xe4]
                } else {
                    [0xff, 0xff, 0xff, 0xff]
                };
                let style = TextStyle {
                    family: ICON_FONT,
                    size: self.px(12.0),
                    weight: 400,
                    align: TextAlign::Center,
                };
                glyph(p, '\u{E73E}', r, &style, fade(check, checked));
            }
            self.focus_ring(p, c, rad);
        }
    }

    fn thickness(&self, p: &mut Painter<'_>, body: &TextStyle, value: &TextStyle) {
        let shown = self.f.slider.map_or(0, |s| s.value.round() as i32);
        self.slider(p, "Thickness", &format!("{shown} px"), body, value);
    }

    /// The zoom slider's ends under it: "Best fit" at the left, "Maximum zoom" at the right
    /// (`ZoomSliderMin_Tooltip`, `ZoomSliderMax_Tooltip`).
    fn zoom_ends(&self, p: &mut Painter<'_>) {
        let Some(s) = self.f.slider else { return };
        let t = theme(self.dark);
        let r = RectF::from(self.f.rect);
        let top = s.thumb.bottom as f32 + self.px(CAPTION_GAP);
        let line = RectF {
            left: r.left + self.px(PAD),
            right: r.right - self.px(PAD),
            top,
            bottom: top + self.px(CAPTION),
        };
        for (text, align) in [
            ("Best fit", TextAlign::Start),
            ("Maximum zoom", TextAlign::End),
        ] {
            p.text(text, line, &self.text(12.0, 400, align), t.icon_secondary);
        }
    }

    /// The slider with its label above it and `shown`, its value, at the right.
    fn slider(
        &self,
        p: &mut Painter<'_>,
        label_text: &str,
        shown: &str,
        body: &TextStyle,
        value: &TextStyle,
    ) {
        self.slider_with(p, &[(label_text, 1.0)], shown, body, value);
    }

    /// [`Self::slider`] with its label cross-fading between `labels`, each at its share.
    fn slider_with(
        &self,
        p: &mut Painter<'_>,
        labels: &[(&str, f32)],
        shown: &str,
        body: &TextStyle,
        value: &TextStyle,
    ) {
        let Some(s) = self.f.slider else { return };
        let t = theme(self.dark);
        let r = RectF::from(self.f.rect);
        let label = RectF {
            left: r.left + self.px(PAD),
            right: r.right - self.px(PAD),
            top: s.thumb.top as f32 - self.px(TITLE + 6.0 - (SLIDER_ROW - THUMB) / 2.0),
            bottom: s.thumb.top as f32 - self.px(6.0 - (SLIDER_ROW - THUMB) / 2.0),
        };
        for &(text, share) in labels {
            if share >= 1.0 {
                p.text(text, label, body, t.icon);
            } else if share > 0.0 {
                p.opacity_within(label, share, |p| p.text(text, label, body, t.icon));
            }
        }
        // A new value at each step of a drag: kept among the passing texts.
        p.text_passing(shown, label, value, t.icon_secondary);
        let id = self.f.slider_id();
        let control = self.f.controls.iter().find(|c| c.id == id);
        // The thumb's accent centre grows under the pointer and shrinks while pressed.
        let centre = self
            .motion
            .flyout_thumb
            .unwrap_or_else(|| thumb_centre_dip(control.map_or(ControlState::Normal, |c| c.state)));
        let parts = slider_parts(&s, thumb_centre_px(centre, self.f.scale_percent));
        paint_slider(p, &parts, self.accent, self.dark, self.f.scale_percent);
        if let Some(c) = control {
            self.focus_ring(p, c, self.px(4.0));
        }
    }

    fn shapes(&self, p: &mut Painter<'_>) {
        let t = theme(self.dark);
        let shapes = self.f.controls.iter().filter(|c| {
            matches!(
                c.id,
                ControlId::ShapeRectangle
                    | ControlId::ShapeOval
                    | ControlId::ShapeLine
                    | ControlId::ShapeArrow
            )
        });
        let Some(radius) = self.segment_track(p, shapes.clone()) else {
            return;
        };
        let icon = TextStyle {
            family: ICON_FONT,
            size: self.px(16.0),
            weight: 400,
            align: TextAlign::Center,
        };
        for c in shapes {
            let r = RectF::from(c.rect);
            let checked = self.weight(c, |s| s == ControlState::Checked);
            let color = self.on_fill(c, mix(t.icon, self.accent, checked));
            if c.id == ControlId::ShapeLine {
                let (cx, cy, h) = (
                    (r.left + r.right) / 2.0,
                    (r.top + r.bottom) / 2.0,
                    self.px(6.0),
                );
                p.line(
                    PointF {
                        x: cx - h,
                        y: cy + h,
                    },
                    PointF {
                        x: cx + h,
                        y: cy - h,
                    },
                    self.px(1.0).max(1.0),
                    color,
                );
            } else {
                glyph(p, c.icon, r, &icon, color);
            }
            self.focus_ring(p, c, radius);
        }
    }

    /// A segmented control's track under `segments` (the shapes, the blur looks), as the GIF
    /// panel's widths: the recessed track, each segment's hover or press fill, and one raised
    /// thumb gliding to the chosen segment ([`crate::segment_glide`]). Returns the segments'
    /// corners; `None` without segments.
    fn segment_track<'a>(
        &self,
        p: &mut Painter<'_>,
        segments: impl DoubleEndedIterator<Item = &'a Control> + Clone,
    ) -> Option<f32> {
        let t = theme(self.dark);
        let (first, last) = (segments.clone().next()?, segments.clone().next_back()?);
        let pad = self.px(2.0);
        let track = RectF {
            left: first.rect.left as f32,
            top: first.rect.top as f32,
            right: last.rect.right as f32,
            bottom: first.rect.bottom as f32,
        }
        .grow(pad);
        let radius = self.px(4.0);
        p.fill_round_rect(track, radius + pad, t.track);
        let mut chosen = None;
        for (i, c) in segments.clone().enumerate() {
            if chosen.is_none() && c.state == ControlState::Checked {
                chosen = Some(i as f32);
            }
            let fill = self.fill(c);
            if fill[3] > 0 {
                p.fill_round_rect(RectF::from(c.rect), radius, fill);
            }
        }
        if let Some(thumb) = self
            .motion
            .flyout_segment
            .or(chosen)
            .and_then(|at| super::looks::segment_thumb_rect(segments.map(|c| c.rect), at))
        {
            self.raised(p, thumb, radius, 1.0);
        }
        Some(radius)
    }

    /// The blur flyout's three looks on their track: icon and name, the current one raised.
    /// The chosen look's icon takes the accent; the names are in one weight, the chosen one
    /// in the primary ink and the others in the secondary, as the GIF panel's widths.
    fn looks(&self, p: &mut Painter<'_>) {
        let t = theme(self.dark);
        let looks = self.f.controls.iter().filter(|c| {
            matches!(
                c.id,
                ControlId::BlurLookBlur | ControlId::BlurLookPixelate | ControlId::BlurLookBlackBox
            )
        });
        let Some(radius) = self.segment_track(p, looks.clone()) else {
            return;
        };
        let icon = TextStyle {
            family: ICON_FONT,
            size: self.px(16.0),
            weight: 400,
            align: TextAlign::Center,
        };
        let label = self.text(14.0, 400, TextAlign::Start);
        for c in looks {
            let r = RectF::from(c.rect);
            let checked = self.weight(c, |s| s == ControlState::Checked);
            let (icon_color, text_color) = (
                self.on_fill(c, mix(t.icon, self.accent, checked)),
                self.on_fill(c, mix(t.icon_secondary, t.icon, checked)),
            );
            let text_w = p.text_width(c.tooltip, &label);
            let (icon_w, gap) = (self.px(16.0), self.px(8.0));
            let left = ((r.left + r.right) / 2.0 - (icon_w + gap + text_w) / 2.0).round();
            let icon_r = RectF {
                left,
                right: left + icon_w,
                ..r
            };
            glyph(p, c.icon, icon_r, &icon, icon_color);
            let text_r = RectF {
                left: left + icon_w + gap,
                right: r.right,
                ..r
            };
            p.text(c.tooltip, text_r, &label, text_color);
            self.focus_ring(p, c, radius);
        }
    }

    /// A colour button: its swatch, the colour's name and a chevron.
    fn color_button(&self, p: &mut Painter<'_>, c: &Control) {
        let t = theme(self.dark);
        let r = RectF::from(c.rect);
        let radius = self.px(4.0);
        p.fill_round_rect(r, radius, t.raised);
        let w = self.px(1.0).max(1.0);
        if let Some(edge) = t.raised_edge {
            p.stroke_round_rect(r.grow(-w / 2.0), radius - w / 2.0, w, edge);
        }
        let fill = self.fill(c);
        if fill[3] > 0 {
            p.fill_round_rect(r, radius, fill);
        }
        let current = self.current_color(c.id);
        let rad = self.px(8.0);
        let centre = PointF {
            x: r.left + self.px(8.0) + rad,
            y: (r.top + r.bottom) / 2.0,
        };
        match current {
            Some(col) => p.fill_ellipse(centre, rad, rad, [col.b, col.g, col.r, 0xff]),
            None => self.no_fill_sign(p, centre, rad),
        }
        p.stroke_ellipse(centre, rad - w / 2.0, rad - w / 2.0, w, t.divider_strong);
        let name = current
            .and_then(|col| {
                PALETTE
                    .iter()
                    .find(|n| (n.color.r, n.color.g, n.color.b) == (col.r, col.g, col.b))
                    .map(|n| n.name)
            })
            .unwrap_or(TRANSPARENT.name);
        let label = RectF {
            left: centre.x + rad + self.px(8.0),
            right: r.right - self.px(24.0),
            ..r
        };
        // Body text, as a ComboBox's; a long name ends with "…".
        p.text_lines(
            name,
            label,
            &self.text(14.0, 400, TextAlign::Start),
            self.on_fill(c, t.icon),
            1,
        );
        // The chevron dips while the field is pressed, as the bars' drop-downs.
        let dip = self.motion.dip(c.id, c.state == ControlState::Pressed) * self.px(DIP_DIP);
        let chevron = RectF {
            left: r.right - self.px(24.0),
            right: r.right - self.px(6.0),
            top: r.top + dip,
            bottom: r.bottom + dip,
        };
        let style = TextStyle {
            family: ICON_FONT,
            size: self.px(10.0),
            weight: 400,
            align: TextAlign::Center,
        };
        glyph(
            p,
            CHEVRON,
            chevron,
            &style,
            self.on_fill(c, t.icon_secondary),
        );
        self.focus_ring(p, c, radius);
    }

    /// No fill's swatch, the disc of radius `rad` at `centre` left empty: a diagonal from
    /// its bottom left to its top right, 1.5 DIP in the critical colour. Its ring is the
    /// caller's, as every swatch's.
    fn no_fill_sign(&self, p: &mut Painter<'_>, centre: PointF, rad: f32) {
        let d = rad * std::f32::consts::FRAC_1_SQRT_2;
        p.line(
            PointF {
                x: centre.x - d,
                y: centre.y + d,
            },
            PointF {
                x: centre.x + d,
                y: centre.y - d,
            },
            self.px(1.5),
            theme(self.dark).critical,
        );
    }

    /// The colour a colour button shows; `None` is No fill.
    fn current_color(&self, id: ControlId) -> Option<Color> {
        match id {
            ControlId::OutlineColor => Some(self.f.style.shape_outline.0),
            _ => self.f.style.shape_fill,
        }
    }

    /// A switch row: its label at the left and a WinUI ToggleSwitch at the right, on (the
    /// accent track, the knob at its end) or off (an outlined track, the knob at its
    /// start); the whole row takes the hover fill, and the knob grows under the pointer.
    fn switch_row(&self, p: &mut Painter<'_>, c: &Control, on: bool) {
        let t = theme(self.dark);
        let r = RectF::from(c.rect);
        let radius = self.px(4.0);
        let fill = self.fill(c);
        if fill[3] > 0 {
            p.fill_round_rect(r, radius, fill);
        }
        let reach = self.px(SWITCH_REACH);
        let (tw, th) = (self.px(SWITCH_TRACK.0), self.px(SWITCH_TRACK.1));
        let top = ((r.top + r.bottom) / 2.0 - th / 2.0).round();
        let track = RectF {
            left: r.right - reach - tw,
            top,
            right: r.right - reach,
            bottom: top + th,
        };
        let label = RectF {
            left: r.left + reach,
            right: track.left - self.px(8.0),
            ..r
        };
        p.text(
            c.tooltip,
            label,
            &self.text(
                14.0,
                if c.id == ControlId::FrameItem(FrameItem::Toggle) {
                    600
                } else {
                    400
                },
                TextAlign::Start,
            ),
            self.on_fill(c, t.icon),
        );
        // The switch moves as every switch does ([`crate::SwitchMotion`]): its knob swells
        // and stretches with the row's hover and press.
        let look = self.motion.knob(c.id).unwrap_or_else(|| {
            SwitchLook::rest(
                on,
                matches!(c.state, ControlState::Hovered | ControlState::Pressed),
                c.state == ControlState::Pressed,
            )
        });
        paint_switch(p, track, look, self.accent, self.dark, self.f.scale_percent);
        self.focus_ring(p, c, radius);
    }

    fn text_button(&self, p: &mut Painter<'_>, c: &Control) {
        let t = theme(self.dark);
        let r = RectF::from(c.rect);
        let radius = self.px(4.0);
        p.fill_round_rect(r, radius, t.raised);
        let w = self.px(1.0).max(1.0);
        if let Some(edge) = t.raised_edge {
            p.stroke_round_rect(r.grow(-w / 2.0), radius - w / 2.0, w, edge);
        }
        let fill = self.fill(c);
        if fill[3] > 0 {
            p.fill_round_rect(r, radius, fill);
        }
        p.text(
            c.tooltip,
            r,
            &self.text(14.0, 400, TextAlign::Center),
            self.on_fill(c, t.icon),
        );
        self.focus_ring(p, c, radius);
    }

    fn item(&self, p: &mut Painter<'_>, c: &Control) {
        let t = theme(self.dark);
        let r = RectF::from(c.rect);
        let radius = self.px(4.0);
        let fill = self.fill(c);
        if fill[3] > 0 {
            p.fill_round_rect(r, radius, fill);
        }
        let icon = TextStyle {
            family: ICON_FONT,
            size: self.px(16.0),
            weight: 400,
            align: TextAlign::Center,
        };
        let icon_r = RectF {
            left: r.left + self.px(12.0),
            right: r.left + self.px(28.0),
            ..r
        };
        let ink = if c.state == ControlState::Disabled {
            t.icon_disabled
        } else {
            self.on_fill(c, t.icon)
        };
        glyph(p, c.icon, icon_r, &icon, ink);
        let label = RectF {
            left: r.left + self.px(menu::LABEL),
            ..r
        };
        p.text(
            c.tooltip,
            label,
            &self.text(14.0, 400, TextAlign::Start),
            ink,
        );
        let keys = menu_keys(c.id);
        if !keys.is_empty() {
            let (dark, scale) = (self.dark, self.f.scale_percent);
            let paint = |p: &mut Painter<'_>| paint_keycaps(p, keys, r, dark, scale);
            // A disabled row's keys dim as the tray's do while the shortcuts are paused.
            if c.state == ControlState::Disabled {
                p.opacity_within(r, keycap::PAUSED, paint);
            } else {
                paint(p);
            }
        }
        self.focus_ring(p, c, radius);
    }
}

#[test]
fn copy_as_png_has_room_for_its_label_and_three_keys_at_every_scale() {
    use super::paint::keycap_width;
    use crate::{Backend, Renderer};

    let renderer = Renderer::new(Backend::Software).unwrap();
    let mut target = renderer
        .offscreen(snip_geometry::Size { w: 1, h: 1 })
        .unwrap();
    let mut painter = target.begin().unwrap();
    let kind = FlyoutKind::Context {
        delete: true,
        undo: true,
        redo: true,
    };
    let style = snip_draw::default_style();
    for scale in 100..=500 {
        let px = |dip| dip_to_px(dip, scale) as f32;
        let f = flyout(kind, Rect::default(), sized(4096, 4096), scale, &style);
        let row = f
            .controls
            .iter()
            .find(|c| c.id == ControlId::MenuCopyPngFile)
            .unwrap();
        let label = TextStyle {
            family: UI_FONT,
            size: px(14.0),
            weight: 400,
            align: TextAlign::Start,
        };
        let text_end =
            row.rect.left as f32 + px(menu::LABEL) + painter.text_width(row.tooltip, &label).ceil();
        let keys = menu_keys(row.id);
        assert_eq!(keys, ["Ctrl", "Shift", "C"]);
        let caps: f32 = keys
            .iter()
            .map(|k| keycap_width(&mut painter, k, &keycap::SMALL, scale))
            .sum();
        let end = row.rect.right as f32 - px(menu::RIGHT);
        let start = end - caps - 2.0 * px(keycap::GAP);
        assert!(
            start - text_end >= px(menu::RIGHT),
            "{scale}%: text ends at {text_end}, keys start at {start}"
        );
        assert!(end < row.rect.right as f32 && row.rect.right < f.rect.right);
        assert!(px(keycap::SMALL.height) < row.rect.height() as f32);
    }
    painter.finish().unwrap();
}
