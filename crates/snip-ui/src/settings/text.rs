//! Text recognition: the switch for it, with the Text extractor's two switches hanging from
//! it (the same keys its capture bar writes), the installed languages and a button to
//! Windows' language settings, where more are added.

use gpui::{AnyElement, App, Entity, IntoElement as _, ParentElement as _, SharedString};

use super::{Model, open_off_thread, setting_selector, switch_card};
use crate::widgets::card::{CardGroup, SettingsCard, section_header};
use crate::widgets::controls::PushButton;
use crate::widgets::icon::glyph;

/// Windows' Language & region page (Microsoft's "Launch Windows Settings" list,
/// Time and language > Language).
const LANGUAGE_SETTINGS: &str = "ms-settings:regionlanguage";

pub(super) fn page(model: &Entity<Model>, cx: &App) -> Vec<AnyElement> {
    let m = model.read(cx);
    let enabled = m.settings().text.enabled;
    let languages: SharedString = match &m.languages {
        None => "Looking for installed languages\u{2026}".into(),
        Some(list) if list.is_empty() => {
            "None: add a language with its text recognition (OCR) in Windows\u{2019} settings"
                .into()
        }
        Some(list) => list.join(", ").into(),
    };
    let recognition = CardGroup::new()
        .row(
            switch_card(
                model,
                "text.enabled",
                "Text recognition",
                |s| s.text.enabled,
                |s, v| s.text.enabled = v,
                false,
                cx,
            )
            .icon(glyph::FONT)
            .description("Read the text in screenshots with Windows\u{2019} own text recognition"),
        )
        // The extractor's switches mean nothing while recognition is off: they fold away.
        .row_if(
            switch_card(
                model,
                "text.extractor_auto_copy",
                "Automatically copy text",
                |s| s.text.extractor_auto_copy,
                |s, v| s.text.extractor_auto_copy = v,
                !enabled,
                cx,
            )
            .dependent()
            .description(
                "Text extractor: the text goes to the clipboard as soon as it is read. Off, you pick the words to copy",
            ),
            enabled,
        )
        .row_if(
            switch_card(
                model,
                "text.extractor_remove_line_breaks",
                "Remove line breaks",
                |s| s.text.extractor_remove_line_breaks,
                |s, v| s.text.extractor_remove_line_breaks = v,
                !enabled,
                cx,
            )
            .dependent()
            .description("Text extractor: the text copied is one line"),
            enabled,
        );
    let languages = SettingsCard::new("text.languages.card", "Installed languages")
        .icon(glyph::LANGUAGE)
        .description(languages)
        .wrap_description()
        // The list fades in where "Looking…" was.
        .description_fades_in(m.languages.is_some())
        .child(
            // `SettingLink_PrintScreenSettings`'s wording.
            PushButton::new("language-settings")
                .label("Change in Windows settings")
                .trailing(glyph::OPEN_OUT)
                .test_selector(setting_selector("text.languages"))
                .on_click(|_, _, cx| {
                    open_off_thread(LANGUAGE_SETTINGS, "Windows' language settings", cx);
                }),
        );
    vec![
        recognition.into_any_element(),
        section_header("Languages", false, cx),
        languages.into_any_element(),
    ]
}
