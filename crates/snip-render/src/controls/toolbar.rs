//! The Quick markup toolbar under a selection and the editor's command row.
//!
//! Order as designed; Snipping Tool's own order
//! is TODO(F7 observe).

use snip_draw::{Color, PALETTE, Style, TRANSPARENT, Tool};
use snip_geometry::Mode;

use super::capture_bar::new_control;
use super::layout::{BUTTON_DIP, Group, row};
use super::{Bar, ControlId, ControlState, Menu};

/// Where a markup toolbar is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolbarKind {
    /// Under the selection on the overlay.
    Overlay,
    /// The editor window's command row.
    Editor,
}

/// Which text tools a markup toolbar shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextTools {
    /// None: text is turned off in the settings (`[text] enabled = false`).
    Hidden,
    /// "Scan text" only, at rest.
    Off,
    /// "Scan text" pressed, with "Copy all text", "Copy selected text" and "Quick redact"
    /// with its options chevron.
    On,
}

/// Width of the chevron beside Quick redact that opens its options, in DIPs.
// TODO(F8 observe): Snipping Tool's split button; snip's own size.
const REDACT_OPTIONS_DIP: f32 = 20.0;

/// The markup toolbar of `kind`, its top-left at 0, 0.
///
/// Overlay: Select, Pen, Highlighter, Eraser, Shapes, Blur | text tools | Undo, Redo |
/// Copy, Save as, Discard. Editor: Undo, Redo | Select, Pen, Highlighter, Eraser, Shapes,
/// Blur | text tools | Crop | Colour picker | Zoom | Save as, Copy, More. The active tool is
/// checked; Undo and Redo are disabled when there is nothing to undo or redo. Pen and highlighter
/// carry their ink colour ([`Bar::ink`]). The text tools group follows `text_tools`: none, Scan
/// text, or Scan text checked with Copy all text, Copy selected text, Quick redact and
/// its options chevron.
pub fn markup_toolbar(
    kind: ToolbarKind,
    scale_percent: u32,
    tool: Tool,
    style: &Style,
    can_undo: bool,
    can_redo: bool,
    text_tools: TextTools,
) -> Bar {
    use ControlId::*;
    let text = match text_tools {
        TextTools::Hidden => vec![],
        TextTools::Off => vec![ScanText],
        TextTools::On => vec![
            ScanText,
            CopyAllText,
            CopySelectedText,
            QuickRedact,
            RedactOptions,
        ],
    };
    let drawing = vec![Select, Pen, Highlighter, Eraser, Shapes, Blur];
    let groups: Vec<Vec<ControlId>> = match kind {
        ToolbarKind::Overlay => vec![drawing, text, vec![Undo, Redo], vec![Copy, Save, Discard]],
        ToolbarKind::Editor => vec![
            vec![Undo, Redo],
            drawing,
            text,
            vec![Crop],
            vec![ColorPick],
            vec![Zoom],
            vec![SaveAs, Copy, More],
        ],
    };
    let text_on = text_tools == TextTools::On;
    let state = |id| match id {
        Undo if !can_undo => ControlState::Disabled,
        Redo if !can_redo => ControlState::Disabled,
        ScanText if text_on => ControlState::Checked,
        _ if is_active(id, tool) => ControlState::Checked,
        _ => ControlState::Normal,
    };
    let mut bar = build(groups, state, scale_percent);
    bar.ink = vec![
        (Pen, opaque(style.pen.0)),
        (Highlighter, opaque(style.highlighter.0)),
    ];
    bar
}

/// The editor's toolbar in crop mode: every tool disabled, Apply and Cancel at the end.
pub fn crop_toolbar(scale_percent: u32) -> Bar {
    use ControlId::*;
    let groups = vec![
        vec![Undo, Redo],
        vec![Select, Pen, Highlighter, Eraser, Shapes, Blur],
        vec![Crop],
        vec![ColorPick],
        vec![Zoom],
        vec![CropApply, CropCancel],
    ];
    let state = |id| match id {
        CropApply | CropCancel => ControlState::Normal,
        _ => ControlState::Disabled,
    };
    build(groups, state, scale_percent)
}

/// The name of palette entry `i` (30 is Transparent).
pub(crate) fn swatch_name(i: u8) -> &'static str {
    PALETTE
        .get(usize::from(i))
        .map_or(TRANSPARENT.name, |n| n.name)
}

fn is_active(id: ControlId, tool: Tool) -> bool {
    matches!(
        (id, tool),
        (ControlId::Select, Tool::Select)
            | (ControlId::Pen, Tool::Pen)
            | (ControlId::Highlighter, Tool::Highlighter)
            | (ControlId::Eraser, Tool::Eraser)
            | (ControlId::Shapes, Tool::Shape(_))
            | (ControlId::Blur, Tool::Blur)
            | (ControlId::Crop, Tool::Crop)
            | (ControlId::ColorPick, Tool::ColorPicker)
    )
}

/// `c` as `[b, g, r, a]`, opaque: the ink bar shows the colour itself.
fn opaque(c: Color) -> [u8; 4] {
    [c.b, c.g, c.r, 255]
}

fn build(
    groups: Vec<Vec<ControlId>>,
    state: impl Fn(ControlId) -> ControlState,
    scale_percent: u32,
) -> Bar {
    let groups = groups
        .into_iter()
        .map(|ids| Group {
            controls: ids
                .into_iter()
                .map(|id| {
                    let width = if id == ControlId::RedactOptions {
                        REDACT_OPTIONS_DIP
                    } else {
                        BUTTON_DIP
                    };
                    (new_control(id, state(id)), width)
                })
                .collect(),
            track: false,
        })
        .collect();
    let (rect, controls) = row(groups, scale_percent, 0, 0);
    let bar = Bar {
        rect,
        controls,
        scale_percent,
        mode: Mode::Rectangle,
        menu: Menu::none(),
        menu_aside: None,
        ink: Vec::new(),
    };
    bar.translate(-rect.left, -rect.top)
}
