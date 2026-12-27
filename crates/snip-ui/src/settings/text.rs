//! Text recognition: a summary card with status, installed languages and Windows' language
//! settings, then the switch for text recognition with Scan text's pen setting
//! and the Text extractor's two switches (the same keys its capture bar writes).

use gpui::{
    AnyElement, App, Entity, InteractiveElement as _, IntoElement as _, ParentElement as _,
    SharedString, div,
};

use super::{Model, open_off_thread, setting_selector, switch_card, switch_card_disabled};
use crate::theme::TypeRamp as _;
use crate::widgets::card::{CardGroup, HeroState, SummaryCard};
use crate::widgets::controls::PushButton;
use crate::widgets::icon::glyph;

/// Windows' Language & region page (Microsoft's "Launch Windows Settings" list,
/// Time and language > Language).
const LANGUAGE_SETTINGS: &str = "ms-settings:regionlanguage";
/// Description under the main Text recognition switch.
const TEXT_DESCRIPTION: &str = "Read text and QR\u{a0}codes in screenshots and pictures";

/// The language list is requested once. Keep only the subtitle for later renders.
pub(super) enum Languages {
    Unread,
    Loading,
    Empty,
    Installed(SharedString),
}

impl Languages {
    pub(super) fn loaded(list: &[String]) -> Self {
        if list.is_empty() {
            Self::Empty
        } else {
            Self::Installed(
                format!(
                    "PP-OCRv6 by PaddlePaddle, plus Windows ({})",
                    list.join(", ")
                )
                .into(),
            )
        }
    }

    fn subtitle(&self) -> SharedString {
        match self {
            Self::Unread | Self::Loading => "Looking for Windows languages\u{2026}".into(),
            Self::Empty => "PP-OCRv6 by PaddlePaddle. No Windows languages installed".into(),
            Self::Installed(summary) => summary.clone(),
        }
    }

    /// The title says Off. Attention is only for a completed, empty language list.
    pub(super) fn hero(&self, enabled: bool) -> HeroState {
        match (enabled, self) {
            (false, _) => HeroState::Off,
            (true, Self::Empty) => HeroState::Attention,
            (true, _) => HeroState::Active,
        }
    }
}

/// The summary card opening Text recognition: on/off status, installed languages and
/// Windows' language settings button.
fn summary(m: &Model, enabled: bool) -> AnyElement {
    let title = if enabled {
        "Text recognition is on"
    } else {
        "Text recognition is off"
    };
    let tag = if enabled { "on" } else { "off" };
    let subtitle = m.languages.subtitle();
    let state = m.languages.hero(enabled);
    let status = div()
        .tnum()
        .debug_selector(move || setting_selector(&format!("text.summary.{tag}")))
        .child(subtitle.clone());

    SummaryCard::new("text.summary", title)
        .tile(glyph::FONT)
        .state(state)
        .setting_selector("text.summary")
        .description(status)
        .line_text(subtitle)
        .child(
            // The same verb as every link to Windows' settings.
            PushButton::new("language-settings")
                .label("Open Windows settings")
                .trailing(glyph::OPEN_OUT)
                .setting_selector("text.languages")
                .on_click(|_, _, cx| {
                    open_off_thread(LANGUAGE_SETTINGS, "Windows\u{2019} language settings", cx);
                }),
        )
        .into_any_element()
}

pub(super) fn page(model: &Entity<Model>, cx: &App) -> Vec<AnyElement> {
    let m = model.read(cx);
    let enabled = m.settings().text.enabled;
    let recognition = CardGroup::new()
        .row(
            switch_card(
                model,
                "text.enabled",
                "Text recognition",
                |s| s.text.enabled,
                |s, v| s.text.enabled = v,
                cx,
            )
            .icon(glyph::FONT)
            .wrap_description()
            .description(TEXT_DESCRIPTION),
        )
        // These mean nothing while recognition is off: they fold away.
        .row_if(
            switch_card_disabled(
                model,
                "text.pen_hides_words",
                "Hide words under pen lines",
                |s| s.text.pen_hides_words,
                |s, v| s.text.pen_hides_words = v,
                !enabled,
                cx,
            )
            .dependent()
            .wrap_description()
            .description("Scan text: thick, solid lines hide words and QR\u{a0}codes"),
            enabled,
        )
        .row_if(
            switch_card_disabled(
                model,
                "text.extractor_auto_copy",
                "Automatically copy text",
                |s| s.text.extractor_auto_copy,
                |s, v| s.text.extractor_auto_copy = v,
                !enabled,
                cx,
            )
            .dependent()
            .wrap_description()
            .description("Text extractor: copy all text at once"),
            enabled,
        )
        .row_if(
            switch_card_disabled(
                model,
                "text.extractor_remove_line_breaks",
                "Remove line breaks",
                |s| s.text.extractor_remove_line_breaks,
                |s, v| s.text.extractor_remove_line_breaks = v,
                !enabled,
                cx,
            )
            .dependent()
            .wrap_description()
            .description("Text extractor: copy as one line"),
            enabled,
        );
    vec![summary(m, enabled), recognition.into_any_element()]
}

#[cfg(test)]
mod tests {
    use super::{Languages, TEXT_DESCRIPTION};

    #[test]
    fn languages_summary_handles_loading_empty_and_loaded() {
        assert!(!TEXT_DESCRIPTION.contains("Windows OCR"));
        assert_eq!(
            Languages::Loading.subtitle(),
            "Looking for Windows languages\u{2026}"
        );
        assert_eq!(
            Languages::loaded(&[]).subtitle(),
            "PP-OCRv6 by PaddlePaddle. No Windows languages installed"
        );
        let langs = vec!["en-GB".to_owned(), "it-IT".to_owned()];
        assert_eq!(
            Languages::loaded(&langs).subtitle(),
            "PP-OCRv6 by PaddlePaddle, plus Windows (en-GB, it-IT)"
        );
    }
}
