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

/// Which text recognition tools a markup toolbar shows. Add text is always present.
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

/// Whether the overlay markup toolbar includes the "Start recording" action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RecordAction {
    /// Not shown (default Snipping Tool flow, Editor, Freeform, or recording disabled).
    Hidden,
    /// Shown and enabled on the standing overlay toolbar (combined capture mode).
    Available,
}

/// Width of the chevron beside Quick redact that opens its options, in DIPs.
// TODO(F8 observe): Snipping Tool's split button; snip's own size.
const REDACT_OPTIONS_DIP: f32 = 20.0;
/// Width of the labelled accent "Record" button on the standing overlay toolbar, in DIPs:
/// room for the 16-DIP glyph, 8-DIP gap, "Record", and horizontal padding inside its inset
/// fill (matching `record_bar::LABELLED_DIP` for "Start").
const RECORD_LABELLED_DIP: f32 = 96.0;

/// The markup toolbar of `kind`, its top-left at 0, 0.
///
/// Overlay: Select, Pen, Highlighter, Eraser, Shapes, Add text, Blur | OCR | Undo, Redo |
/// Pin, Copy, Save as, Discard [| Record]. Editor: Undo, Redo | Select, Pen, Highlighter,
/// Eraser, Shapes, Add text, Blur | OCR | Crop | Colour picker | Zoom | Save as, Copy, More.
/// The active tool is checked; Undo and Redo are disabled when there is nothing to undo or
/// redo. Pen and highlighter carry their ink colour ([`Bar::ink`]). The text tools group
/// follows `text_tools`: none, Scan text, or Scan text checked with Copy all text, Copy
/// selected text, Quick redact and its options chevron. `record_action` adds a divider and
/// the labelled accent [`ControlId::RecordSelection`] button at the right end of the overlay
/// toolbar only.
#[allow(
    clippy::too_many_arguments,
    reason = "pure toolbar layout builder; each argument is a distinct control state"
)]
pub fn markup_toolbar(
    kind: ToolbarKind,
    scale_percent: u32,
    tool: Tool,
    style: &Style,
    can_undo: bool,
    can_redo: bool,
    text_tools: TextTools,
    record_action: RecordAction,
) -> Bar {
    markup_toolbar_with_pin(
        kind,
        scale_percent,
        tool,
        style,
        can_undo,
        can_redo,
        text_tools,
        record_action,
        true,
    )
}

/// [`markup_toolbar`], with the overlay's Pin button only while `pin` (`[screenshots]
/// pins`): without it the last group is Copy, Save as, Discard, laid out with no gap where
/// it was.
#[allow(
    clippy::too_many_arguments,
    reason = "pure toolbar layout builder; each argument is a distinct control state"
)]
pub fn markup_toolbar_with_pin(
    kind: ToolbarKind,
    scale_percent: u32,
    tool: Tool,
    style: &Style,
    can_undo: bool,
    can_redo: bool,
    text_tools: TextTools,
    record_action: RecordAction,
    pin: bool,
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
    let drawing = drawing_tools();
    let groups: Vec<Vec<ControlId>> = match kind {
        ToolbarKind::Overlay => {
            let finish = if pin {
                vec![Pin, Copy, Save, Discard]
            } else {
                vec![Copy, Save, Discard]
            };
            let mut groups = vec![drawing, text, vec![Undo, Redo], finish];
            if record_action == RecordAction::Available {
                groups.push(vec![RecordSelection]);
            }
            groups
        }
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

fn drawing_tools() -> Vec<ControlId> {
    use ControlId::*;
    vec![Select, Pen, Highlighter, Eraser, Shapes, AddText, Blur]
}

/// The editor's toolbar in crop mode: every tool disabled, Apply and Cancel at the end.
pub fn crop_toolbar(scale_percent: u32) -> Bar {
    use ControlId::*;
    let groups = vec![
        vec![Undo, Redo],
        drawing_tools(),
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

/// The name of palette entry `i` (30 is No fill).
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
            | (ControlId::AddText, Tool::Text)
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
                    let width = match id {
                        ControlId::RedactOptions => REDACT_OPTIONS_DIP,
                        ControlId::RecordSelection => RECORD_LABELLED_DIP,
                        _ => BUTTON_DIP,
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

#[cfg(test)]
mod tests {
    use snip_draw::{Tool, default_style};

    use super::{RecordAction, TextTools, ToolbarKind, markup_toolbar};
    use crate::controls::{ControlId, ControlState, access_keys};

    fn ids(bar: &crate::controls::Bar) -> Vec<ControlId> {
        bar.controls.iter().map(|c| c.id).collect()
    }

    #[test]
    fn overlay_markup_toolbar_includes_record_button_when_available() {
        use ControlId::*;
        let bar = markup_toolbar(
            ToolbarKind::Overlay,
            100,
            Tool::Select,
            &default_style(),
            false,
            false,
            TextTools::Off,
            RecordAction::Available,
        );
        assert_eq!(
            ids(&bar),
            [
                Select,
                Pen,
                Highlighter,
                Eraser,
                Shapes,
                AddText,
                Blur,
                ScanText,
                Undo,
                Redo,
                Pin,
                Copy,
                Save,
                Discard,
                RecordSelection,
            ]
        );
        let discard = bar
            .controls
            .iter()
            .find(|c| c.id == Discard)
            .expect("discard button");
        let btn = bar
            .controls
            .iter()
            .find(|c| c.id == RecordSelection)
            .expect("record button");
        assert_eq!(btn.tooltip, "Start recording");
        assert_eq!(btn.icon, '\u{E7C8}');
        assert_eq!(btn.state, ControlState::Normal);
        assert_eq!(btn.rect.width(), 96);
        assert!(btn.rect.left - discard.rect.right > 4);
        assert_eq!(access_keys(RecordSelection), Some("V"));
        assert_ne!(access_keys(RecordSelection), access_keys(Redo));
    }

    #[test]
    fn overlay_markup_toolbar_omits_record_button_when_hidden() {
        use ControlId::*;
        let overlay = markup_toolbar(
            ToolbarKind::Overlay,
            100,
            Tool::Select,
            &default_style(),
            false,
            false,
            TextTools::Off,
            RecordAction::Hidden,
        );
        assert!(!ids(&overlay).contains(&RecordSelection));
        assert_eq!(
            ids(&overlay),
            [
                Select,
                Pen,
                Highlighter,
                Eraser,
                Shapes,
                AddText,
                Blur,
                ScanText,
                Undo,
                Redo,
                Pin,
                Copy,
                Save,
                Discard,
            ]
        );
        // Editor toolbar never includes RecordSelection even if Available is passed.
        let editor = markup_toolbar(
            ToolbarKind::Editor,
            100,
            Tool::Select,
            &default_style(),
            false,
            false,
            TextTools::Off,
            RecordAction::Available,
        );
        assert!(!ids(&editor).contains(&RecordSelection));
    }

    #[test]
    fn overlay_markup_toolbar_without_pin_closes_the_gap() {
        use ControlId::*;
        let bar = |pin| {
            super::markup_toolbar_with_pin(
                ToolbarKind::Overlay,
                100,
                Tool::Select,
                &default_style(),
                false,
                false,
                TextTools::Off,
                RecordAction::Hidden,
                pin,
            )
        };
        let (with, without) = (bar(true), bar(false));
        assert!(!ids(&without).contains(&Pin));
        let last = |b: &crate::controls::Bar| ids(b)[ids(b).len() - 3..].to_vec();
        assert_eq!(last(&without), [Copy, Save, Discard]);
        // Copy takes Pin's place, and the bar is one button shorter.
        let at =
            |b: &crate::controls::Bar, id| b.controls.iter().find(|c| c.id == id).unwrap().rect;
        assert_eq!(at(&without, Copy).left, at(&with, Pin).left);
        assert_eq!(
            with.rect.width() as i32 - without.rect.width() as i32,
            at(&with, Copy).left - at(&with, Pin).left
        );
    }
}
