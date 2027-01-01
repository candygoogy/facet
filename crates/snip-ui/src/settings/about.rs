//! About: snip's card (its icon, name, version and promise, and a button that copies the
//! version), the switch that lets Facet go online with what it knows of new versions, the
//! third-party licences and the log folder.

use std::path::PathBuf;
use std::time::Duration;

use gpui::{
    AnyElement, App, ClipboardItem, Context, Entity, IntoElement as _, ParentElement as _,
    SharedString, Styled as _, div, px,
};
use snip_settings::Online;

use super::{Model, switch_opt};
use crate::client::{Change, data_dir};
use crate::theme::TypeRamp as _;
use crate::updates::{self, CANCEL, DOWNLOAD, INSTALL, NEWS, Now, Updates};
use crate::widgets::card::{CardGroup, SettingsCard, SummaryCard};
use crate::widgets::controls::{ButtonKind, PushButton, TextLink};
use crate::widgets::icon::{AppIcon, glyph};
use crate::widgets::progress::ProgressLine;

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

/// The switch that decides alone whether anything of Facet's goes online.
pub const ONLINE: &str = "Allow Facet to go online";
/// See [`ONLINE`].
pub const ONLINE_LINE: &str = "Checks GitHub once a day and downloads updates only when you \
    choose to. Update checks never send your captures";
/// The updates row's button while there is nothing new.
pub const CHECK: &str = "Check for updates";
/// See [`CHECK`]: what it says meanwhile.
pub const CHECKING: &str = "Checking\u{2026}";

/// What the Copy version button puts on the clipboard: the name and the version, as a bug
/// report wants it.
fn version_text() -> String {
    format!("{NAME} {}", env!("CARGO_PKG_VERSION"))
}

/// What Facet knows of new versions, under the switch, with the one thing to do about it.
fn updates_row(cx: &mut App) -> SettingsCard {
    let updates = updates::shared(cx);
    let (now, checked) = {
        let u = updates.read(cx);
        (u.now().clone(), u.checked_text())
    };
    let title = now.title();
    // Home's bar says it in sentences; a setting's line has no full stop.
    let line: SharedString = match &now {
        Now::Unknown | Now::UpToDate | Now::Checking => checked,
        now => now.line().trim_end_matches('.').to_owned().into(),
    };
    // A download that counts on is one state, and so is a time that is told anew.
    let content: SharedString = match &now {
        Now::Off => "off".into(),
        Now::Failed(what) => format!("{what:?}").into(),
        _ => title.clone(),
    };
    let mut card = SettingsCard::new("about.updates", title.clone())
        .lower()
        .icon(glyph::SYNC)
        .tnum()
        .description(line)
        .wrap_description()
        .fresh(content)
        .test_selector(super::setting_selector("about.updates"));
    if let Now::Available { .. } = now {
        let updates = updates.clone();
        card = card.description_link(
            TextLink::new("news", NEWS)
                .test_selector(super::setting_selector("about.updates.news"))
                .on_click(move |_, _, cx| updates.update(cx, |u, cx| u.show_news(cx))),
        );
    }
    if let Some(value) = now.progress() {
        card = card.child(
            div()
                .w(px(150.0))
                .mr(px(8.0))
                .child(ProgressLine::new("download", title, value)),
        );
    }
    type Act = fn(&mut Updates, &mut Context<Updates>);
    let (label, act): (&'static str, Act) = match &now {
        Now::Installing { .. } => return card,
        Now::Off | Now::Unknown | Now::UpToDate | Now::Checking => (CHECK, Updates::check),
        Now::Failed(updates::Failed::Check) => (CHECK, Updates::check),
        Now::Available { .. } => (DOWNLOAD, Updates::download),
        Now::Downloading { .. }
        | Now::WaitingForRecording { .. }
        | Now::WaitingForPicture { .. } => (CANCEL, Updates::cancel),
        Now::Ready { .. } => (INSTALL, Updates::install),
        Now::Failed(_) => (crate::home::TRY_AGAIN, Updates::try_again),
    };
    let checking = now == Now::Checking;
    let mut button = PushButton::new("updates-button")
        .label(label)
        .disabled(checking)
        .setting_selector("about.updates.button")
        .on_click(move |e, _, cx| {
            // The second click of a double click is for the button that was there first.
            if e.click_count() <= 1 {
                updates.update(cx, act);
            }
        });
    if label == CHECK {
        button = button.swaps_to_label(CHECKING, checking);
    }
    if now == Now::Off {
        button = button.trailing(glyph::OPEN_OUT);
    }
    card.child(button)
}

pub(super) fn page(model: &Entity<Model>, cx: &mut App) -> Vec<AnyElement> {
    let on = model.read(cx).settings().general.online == Online::On;
    let answered = model.clone();
    let switch = switch_opt("general.online", ONLINE, on, None, move |yes, cx| {
        answered.update(cx, |m, cx| m.queue(Change::Online(yes), cx));
    });
    let online = CardGroup::new()
        .row(
            SettingsCard::new("general.online", ONLINE)
                .child(switch)
                .icon(glyph::GLOBE)
                .description(ONLINE_LINE)
                .wrap_description(),
        )
        .row(updates_row(cx));
    let m = model.read(cx);
    let copied = m.version_copied.is_some();
    let logs_text: SharedString = m
        .logs_note
        .clone()
        .unwrap_or_else(|| "Recent diagnostic logs".into());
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
            .line_text(VERSION_LINE)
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
        online.into_any_element(),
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
