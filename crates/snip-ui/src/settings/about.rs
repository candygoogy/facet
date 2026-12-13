//! About: snip's card (its icon, name, version and promise, and a button that copies the
//! version), the third-party licences and the log folder.

use std::path::PathBuf;
use std::time::Duration;

use gpui::{
    AnyElement, App, ClipboardItem, Entity, IntoElement as _, ParentElement as _, SharedString, div,
};

use super::Model;
use crate::client::data_dir;
use crate::theme::TypeRamp as _;
use crate::widgets::card::{SettingsCard, SummaryCard};
use crate::widgets::controls::{ButtonKind, PushButton};
use crate::widgets::icon::{AppIcon, glyph};

/// The licences of the software built into snip, beside the program (the build ships it).
const LICENCES_FILE: &str = "THIRD-PARTY.txt";
/// The program's name as About shows it.
const NAME: &str = "Facet";
/// The version and tagline line under the name, built at compile time.
const VERSION_LINE: &str = concat!(
    "Version ",
    env!("CARGO_PKG_VERSION"),
    " \u{b7} every screenshot, instantly"
);
/// How long the Copy version button says "Copied".
const COPIED_FOR: Duration = Duration::from_millis(1600);

/// What the Copy version button puts on the clipboard: the name and the version, as a bug
/// report wants it.
fn version_text() -> String {
    format!("{NAME} {}", env!("CARGO_PKG_VERSION"))
}

pub(super) fn page(model: &Entity<Model>, cx: &App) -> Vec<AnyElement> {
    let m = model.read(cx);
    let copied = m.version_copied.is_some();
    let logs_text: SharedString = m
        .logs_note
        .clone()
        .unwrap_or_else(|| "Diagnostic logs from the last 7 days".into());
    let licences_text: SharedString = m
        .licences_note
        .clone()
        .unwrap_or_else(|| "Open-source licences used in Facet".into());

    let summary = {
        let model = model.clone();
        SummaryCard::new("about.summary", NAME)
            .large_title()
            .lead(AppIcon::new(40.0))
            .description(div().tnum().child(VERSION_LINE))
            .child(
                // "Copied" swaps in as the renderer's Copied check does, the button as wide
                // as "Copy version" throughout.
                PushButton::new("copy-version")
                    .icon(glyph::COPY)
                    .label("Copy version")
                    .swaps_to(glyph::CHECK, "Copied", copied)
                    .setting_selector("about.copy_version")
                    .on_click(move |_, _, cx| copy_version(&model, cx)),
            )
    };
    let licences = {
        let model = model.clone();
        // `ThirdPartySoftwareAcknowledgments`, in sentence case.
        SettingsCard::new(
            "about.licences.card",
            "Third-party software acknowledgments",
        )
        .icon(glyph::DOCUMENT)
        .description(licences_text)
        .child(
            PushButton::new("open-licences")
                .kind(ButtonKind::Hyperlink)
                .label("View licences")
                .setting_selector("about.licences")
                .on_click(move |_, _, cx| open_licences(&model, cx)),
        )
    };
    let logs = {
        let model = model.clone();
        SettingsCard::new("about.logs.card", "Logs")
            .icon(glyph::REPORT)
            .tnum()
            .description(logs_text)
            .child(
                PushButton::new("open-logs")
                    .kind(ButtonKind::Hyperlink)
                    .label("Open log folder")
                    .setting_selector("about.logs")
                    .on_click(move |_, _, cx| open_logs(&model, cx)),
            )
    };
    vec![
        summary.into_any_element(),
        licences.into_any_element(),
        logs.into_any_element(),
    ]
}

/// Puts [`version_text`] on the clipboard; the button says "Copied" for a moment.
fn copy_version(model: &Entity<Model>, cx: &mut App) {
    cx.write_to_clipboard(ClipboardItem::new_string(version_text()));
    let n = model.update(cx, |m, cx| {
        let n = m.version_copied.map_or(1, |n| n.wrapping_add(1));
        m.version_copied = Some(n);
        cx.notify();
        n
    });
    let model = model.downgrade();
    cx.spawn(async move |cx| {
        cx.background_executor().timer(COPIED_FOR).await;
        let _ = model.update(cx, |m, cx| {
            // A later copy keeps the word for its own moment.
            if m.version_copied == Some(n) {
                m.version_copied = None;
                cx.notify();
            }
        });
    })
    .detach();
}

/// Core's log folder: the data folder's `logs`.
fn logs_dir() -> Option<PathBuf> {
    data_dir().map(|d| d.join("logs"))
}

fn open_logs(model: &Entity<Model>, cx: &mut App) {
    let model = model.downgrade();
    cx.spawn(async move |cx| {
        let dir = cx
            .background_executor()
            .spawn(async {
                match logs_dir() {
                    Some(dir) if dir.is_dir() => Ok(dir),
                    Some(_) => Err("No logs yet"),
                    None => Err("The log folder is unknown"),
                }
            })
            .await;
        let note = match dir {
            Ok(dir) => {
                cx.update(|cx| cx.open_with_system(&dir));
                None
            }
            Err(msg) => Some(msg),
        };
        let _ = model.update(cx, |m, cx| {
            m.logs_note = note.map(SharedString::from);
            cx.notify();
        });
    })
    .detach();
}

fn open_licences(model: &Entity<Model>, cx: &mut App) {
    let model = model.downgrade();
    cx.spawn(async move |cx| {
        let file = cx
            .background_executor()
            .spawn(async {
                let file = std::env::current_exe()
                    .ok()
                    .and_then(|exe| Some(exe.parent()?.join(LICENCES_FILE)));
                match file {
                    Some(file) if file.is_file() => Ok(file),
                    _ => Err(format!("{LICENCES_FILE} isn\u{2019}t beside facet-ui.exe")),
                }
            })
            .await;
        let note = match file {
            Ok(file) => {
                cx.update(|cx| cx.open_with_system(&file));
                None
            }
            Err(msg) => Some(msg),
        };
        let _ = model.update(cx, |m, cx| {
            m.licences_note = note.map(SharedString::from);
            cx.notify();
        });
    })
    .detach();
}
