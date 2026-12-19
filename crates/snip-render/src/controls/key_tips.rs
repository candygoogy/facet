//! Access keys: Alt shows a key
//! tip under each control that has one, as Windows' access keys do, and the letter then
//! acts on it. The tips are the tooltip's panel and text, smaller: one design for the
//! little labels a bar's buttons show ([`super::paint_tooltip_with`]).
//!
//! The capture bar's controls and the Quick markup toolbar's have letters. A tip of two
//! letters (Eraser's ER, the text tools' T…) takes them one after the other: the first
//! narrows the tips shown to those it starts ([`KeyTips::find`], [`KeyTips::narrowed`]).

use std::borrow::Cow;

use snip_geometry::{Rect, dip_to_px};

use super::tooltip::{Tooltip, paint_tooltip_with};
use super::{Bar, ControlId, ControlState};
use crate::painter::{Backdrop, Painter};

/// A key tip's height and least width (a square keycap for one letter), the padding across
/// its letters, and its distance below the control's bottom edge, in DIPs.
// TODO(F8 observe): Snipping Tool's key tips; WinUI's KeyTip is a ToolTip, so the
// tooltip's look and gap, on a smaller panel.
const HEIGHT_DIP: f32 = 20.0;
const PAD_X_DIP: f32 = 5.0;
const BELOW_DIP: f32 = 6.0;
/// The advance of one capital in Caption text, in DIPs: generous, so none is cut.
const CHAR_DIP: f32 = 8.0;

/// The access key of control `id` (`<control>/AccessKey`), or
/// `None` when it has none.
pub fn access_keys(id: ControlId) -> Option<&'static str> {
    match id {
        // `snippingModeDropdown/AccessKey`.
        ControlId::ModeMenu => Some("A"),
        // `OverlayCaptureModeSwitch/AccessKey`: one key for both sides of the switch.
        ControlId::Photo | ControlId::Video => Some("S"),
        // `LiveAnnotationButton/AccessKey`.
        ControlId::QuickMarkup => Some("Q"),
        // `OverlayTextExtractorButton/AccessKey`: two-letter `TE` stays prefix-free with
        // Scan text's `TC`, `TQ`, `TY` when both bars show together.
        ControlId::ToolTextExtractor => Some("TE"),
        // `MoreToolsButton/AccessKey`.
        ControlId::MoreTools => Some("M"),
        // `Close`.
        ControlId::Close => Some("X"),
        // The Quick markup toolbar: the tools, the text tools, Undo, Redo and Copy.
        // Save as ("SA") has none here: its S would be the switch's, a letter apart; Ctrl+S
        // saves.
        ControlId::Pen => Some("B"),
        ControlId::Highlighter => Some("H"),
        ControlId::Eraser => Some("ER"),
        ControlId::Shapes => Some("P"),
        ControlId::AddText => Some("TA"),
        ControlId::CopyAllText => Some("TC"),
        ControlId::QuickRedact => Some("TQ"),
        ControlId::RedactOptions => Some("TY"),
        ControlId::Undo => Some("U"),
        ControlId::Redo => Some("R"),
        ControlId::RecordSelection => Some("V"),
        ControlId::Copy => Some("C"),
        // Facet's own: P is Shapes', so Pin's second letter.
        ControlId::Pin => Some("I"),
        _ => None,
    }
}

/// One key tip: its letters, the control they act on, and its badge.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct KeyTip {
    /// The access key, as the sheet writes it.
    pub keys: &'static str,
    /// What the key acts on: for the Photo and Video switch, the side it switches to.
    pub id: ControlId,
    /// The badge, in physical pixels.
    pub rect: Rect,
    /// Its bar's scale, which it is painted at.
    pub scale_percent: u32,
}

/// The key tips shown: one bar's, or the capture bar's and the toolbar's
/// ([`KeyTips::join`]).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct KeyTips {
    /// The tips, in the bars' order.
    pub tips: Vec<KeyTip>,
}

/// What the letters typed so far reach among the tips ([`KeyTips::find`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyMatch {
    /// A tip's whole key: it acts on this control.
    Acts(ControlId),
    /// The start of one or more tips' keys: the next letter decides.
    Starts,
    /// No tip's.
    None,
}

impl KeyTips {
    /// What the letters `typed` reach (case ignored): a tip whose key they are, or the
    /// start of some tips' keys.
    pub fn find(&self, typed: &str) -> KeyMatch {
        let typed = typed.to_ascii_uppercase();
        if let Some(t) = self.tips.iter().find(|t| t.keys == typed) {
            return KeyMatch::Acts(t.id);
        }
        if !typed.is_empty() && self.tips.iter().any(|t| t.keys.starts_with(&typed)) {
            return KeyMatch::Starts;
        }
        KeyMatch::None
    }

    /// The tips whose keys start with `typed` (case ignored), the others gone.
    #[must_use]
    pub fn narrowed(mut self, typed: &str) -> KeyTips {
        let typed = typed.to_ascii_uppercase();
        self.tips.retain(|t| t.keys.starts_with(&typed));
        self
    }

    /// These tips and `other`'s after them, but for a key these have already.
    #[must_use]
    pub fn join(mut self, other: KeyTips) -> KeyTips {
        for t in other.tips {
            if !self.tips.iter().any(|o| o.keys == t.keys) {
                self.tips.push(t);
            }
        }
        self
    }

    /// Where the tips paint, all of them; `None` without any.
    pub fn area(&self) -> Option<Rect> {
        self.tips.iter().map(|t| t.rect).reduce(|a, b| a.union(&b))
    }
}

/// Whether `id` is a side of the Photo and Video switch.
fn is_switch_side(id: ControlId) -> bool {
    matches!(id, ControlId::Photo | ControlId::Video)
}

/// The key tips of `bar`'s enabled controls that have an access key, each centred under its
/// control just below the bar, where a button's tooltip stands, and kept inside `bounds`.
/// The Photo and Video switch has one tip, under the whole switch, acting on the side not
/// selected. Controls the bar does not have (Quick markup and More tools on the Record
/// side) have none.
pub fn bar_key_tips(bar: &Bar, bounds: Rect) -> KeyTips {
    let scale = bar.scale_percent;
    let px = |dip: f32| dip_to_px(dip, scale);
    let mut tips: Vec<KeyTip> = Vec::new();
    for c in &bar.controls {
        let Some(keys) = access_keys(c.id) else {
            continue;
        };
        if c.state == ControlState::Disabled || tips.iter().any(|t| t.keys == keys) {
            continue;
        }
        let (id, under) = if is_switch_side(c.id) {
            let sides = || bar.controls.iter().filter(|o| is_switch_side(o.id));
            let span = sides().map(|o| o.rect).fold(c.rect, |a, b| a.union(&b));
            let to = sides().find(|o| o.state != ControlState::Checked);
            (to.map_or(c.id, |o| o.id), span)
        } else {
            (c.id, c.rect)
        };
        let w = px(HEIGHT_DIP).max(px(keys.len() as f32 * CHAR_DIP + 2.0 * PAD_X_DIP));
        let h = px(HEIGHT_DIP);
        let x = ((under.left + under.right) / 2 - w / 2)
            .clamp(bounds.left, (bounds.right - w).max(bounds.left));
        let y = (bar.rect.bottom - px(BAR_INSET_DIP) + px(BELOW_DIP))
            .clamp(bounds.top, (bounds.bottom - h).max(bounds.top));
        tips.push(KeyTip {
            keys,
            id,
            rect: Rect {
                left: x,
                top: y,
                right: x + w,
                bottom: y + h,
            },
            scale_percent: scale,
        });
    }
    KeyTips { tips }
}

/// The space between a bar's bottom edge and its buttons' (the bar's padding), in DIPs:
/// the tips stand [`BELOW_DIP`] below the buttons, as a tooltip does.
const BAR_INSET_DIP: f32 = (super::layout::BAR_HEIGHT_DIP - super::layout::BUTTON_DIP) / 2.0;

/// Paints `tips` at `opacity` (0.0 to 1.0), each in the tooltip's look; their shadow kept
/// in `backdrop` between frames.
pub fn paint_key_tips(
    p: &mut Painter<'_>,
    tips: &KeyTips,
    dark: bool,
    opacity: f32,
    backdrop: &Backdrop,
) {
    for t in &tips.tips {
        let tip = Tooltip {
            text: Cow::Borrowed(t.keys),
            rect: t.rect,
            crumb: None,
        };
        paint_tooltip_with(p, &tip, dark, t.scale_percent, opacity, backdrop);
    }
}

#[cfg(test)]
mod tests {
    use snip_draw::{Tool, default_style};
    use snip_geometry::{Mode, Monitor, MonitorId, Rect};

    use super::*;
    use crate::controls::{RecordAction, TextTools, ToolbarKind, capture_bar, markup_toolbar};

    #[test]
    fn capture_bar_and_overlay_toolbar_access_keys_are_prefix_free() {
        let m = Monitor {
            id: MonitorId(1),
            bounds: Rect {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            scale_percent: 100,
            hdr: false,
        };
        let cap = capture_bar(&m, Mode::Rectangle, true, true, false, true);
        let tb = markup_toolbar(
            ToolbarKind::Overlay,
            100,
            Tool::Select,
            &default_style(),
            true,
            true,
            TextTools::On,
            RecordAction::Available,
        );
        let tips = bar_key_tips(&cap, m.bounds).join(bar_key_tips(&tb, m.bounds));
        for (i, a) in tips.tips.iter().enumerate() {
            for (j, b) in tips.tips.iter().enumerate() {
                if i == j {
                    continue;
                }
                assert!(
                    !b.keys.starts_with(a.keys),
                    "access key collision: {:?} ({}) shadows {:?} ({})",
                    a.id,
                    a.keys,
                    b.id,
                    b.keys
                );
            }
        }
        assert_eq!(tips.find("T"), KeyMatch::Starts);
        assert_eq!(tips.find("TA"), KeyMatch::Acts(ControlId::AddText));
        assert_eq!(
            tips.find("TE"),
            KeyMatch::Acts(ControlId::ToolTextExtractor)
        );
        assert_eq!(tips.find("TC"), KeyMatch::Acts(ControlId::CopyAllText));
        assert_eq!(tips.find("TQ"), KeyMatch::Acts(ControlId::QuickRedact));
        assert_eq!(tips.find("TY"), KeyMatch::Acts(ControlId::RedactOptions));
    }
}
