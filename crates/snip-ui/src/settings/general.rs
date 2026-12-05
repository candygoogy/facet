//! General: start at sign-in, the tray icon and the pause switch, then Notifications: the
//! preview after a capture or a recording and its style. Those keys live under
//! `[screenshots]` in the settings file, but a saved recording's notice follows them too.

use gpui::{AnyElement, App, Entity, IntoElement as _, ParentElement as _, SharedString};
use snip_settings::Notification;

use super::screenshots::select_control;
use super::{Model, setting_selector, switch_card};
use crate::home::{NOT_RUNNING, PAUSE};
use crate::widgets::card::{CardGroup, SettingsCard, section_header};
use crate::widgets::controls::{PushButton, Toggle};
use crate::widgets::icon::glyph;

/// The start-at-sign-in switch's title.
pub(crate) const START_AT_SIGN_IN: &str = "Start at sign-in";
/// Its description (on the welcome page too).
pub(crate) const START_AT_SIGN_IN_DESCRIPTION: &str = "So the shortcuts work from the start";
/// The line while Task Manager's Startup apps has Facet turned off.
pub(crate) const START_AT_SIGN_IN_OFF_IN_WINDOWS: &str =
    "Turned off in Task Manager\u{2019}s Startup apps: turn Facet on there too";

/// How long the corner preview stays; a value written by hand that the list lacks still
/// shows (as the drop-down's placeholder).
const PREVIEW_SECONDS: [(u8, &str); 14] = [
    (1, "1 second"),
    (2, "2 seconds"),
    (3, "3 seconds"),
    (4, "4 seconds"),
    (5, "5 seconds"),
    (6, "6 seconds"),
    (7, "7 seconds"),
    (8, "8 seconds"),
    (9, "9 seconds"),
    (10, "10 seconds"),
    (15, "15 seconds"),
    (20, "20 seconds"),
    (25, "25 seconds"),
    (30, "30 seconds"),
];

/// Windows' Notifications page (System > Notifications), where "Set priority
/// notifications" lets Facet through Do Not Disturb.
pub(super) const NOTIFICATION_SETTINGS: &str = "ms-settings:notifications";

/// The priority notifications row's line.
pub const PRIORITY_DESCRIPTION: &str = "Add Facet to Windows\u{2019} priority notifications";
/// The line while Windows has had no notification from Facet, so doesn't list it yet: the
/// button sends one first.
pub const PRIORITY_DESCRIPTION_FIRST: &str =
    "Windows lists Facet after its first notification, so the button sends one first";

/// What shows after a capture or a recording.
const NOTIFICATIONS: [(Notification, &str); 2] = [
    (Notification::Windows, "Windows notification"),
    (Notification::Card, "Card in the corner"),
];

pub(super) fn page(model: &Entity<Model>, cx: &App) -> Vec<AnyElement> {
    let m = model.read(cx);
    let core_down = m.core_down;
    let paused = m.paused;
    let answered = m.answered;
    let pause = {
        let model = model.clone();
        SettingsCard::new("general.pause.card", PAUSE)
            .icon(glyph::PAUSE)
            .description(if core_down {
                NOT_RUNNING
            } else {
                "Facet\u{2019}s shortcuts are off until you turn this off or Facet restarts"
            })
            .child(
                // Until Core first answers, a stand-in of its own shows (greyed, off): the
                // answer then draws the switch's first frame, which takes its state without a
                // fade. Later changes fade as usual.
                Toggle::new(
                    if answered {
                        "general.pause"
                    } else {
                        "general.pause.waiting"
                    },
                    PAUSE,
                )
                .checked(paused.unwrap_or(false))
                .disabled(paused.is_none())
                .test_selector(setting_selector("general.pause"))
                .on_change(move |on, _, cx| model.update(cx, |m, cx| m.set_paused(on, cx))),
            )
    };
    vec![
        switch_card(
            model,
            "general.start_at_sign_in",
            START_AT_SIGN_IN,
            |s| s.general.start_at_sign_in,
            |s, v| s.general.start_at_sign_in = v,
            false,
            cx,
        )
        .icon(glyph::POWER)
        .description(
            // Task Manager's Startup apps can turn the Run entry off behind Facet's back.
            if m.settings().general.start_at_sign_in
                && snip_win::windows_records::startup_off_in_windows()
            {
                START_AT_SIGN_IN_OFF_IN_WINDOWS
            } else {
                START_AT_SIGN_IN_DESCRIPTION
            },
        )
        .into_any_element(),
        switch_card(
            model,
            "general.tray_icon",
            "Show tray icon",
            |s| s.general.tray_icon,
            |s, v| s.general.tray_icon = v,
            false,
            cx,
        )
        .icon(glyph::TASKBAR)
        .description("Facet\u{2019}s icon and menu in the notification area of the taskbar")
        .into_any_element(),
        pause.into_any_element(),
        section_header("Notifications", false, cx),
        notifications(model, cx),
    ]
}

/// The preview after a capture or a recording: its two switches, then its style, Do Not
/// Disturb and time hanging under both.
fn notifications(model: &Entity<Model>, cx: &App) -> AnyElement {
    let m = model.read(cx);
    let sh = &m.settings().screenshots;
    // Before Facet's first notification Windows doesn't list it; unknown counts as listed.
    let priority_line = if m.notified == Some(false) {
        PRIORITY_DESCRIPTION_FIRST
    } else {
        PRIORITY_DESCRIPTION
    };
    let seconds = sh.preview_seconds;
    let odd_seconds = (!PREVIEW_SECONDS.iter().any(|(v, _)| *v == seconds))
        .then(|| SharedString::from(format!("{seconds} seconds")));
    // The preview's style, Do Not Disturb and time hang under both preview switches (the
    // error switch right under "Show a preview"): they matter while either preview can
    // show, so they fold only once both are off; the preview time only for the card.
    let previews = sh.preview || sh.preview_errors;
    let card_style = sh.notification == Notification::Card;
    let style_line = if card_style {
        "Facet\u{2019}s card in the corner of the screen"
    } else {
        "A notification stays in Windows\u{2019} notification centre"
    };
    CardGroup::new()
        .row(
            switch_card(
                model,
                "screenshots.preview",
                "Show a preview after a capture or recording",
                |s| s.screenshots.preview,
                |s, v| s.screenshots.preview = v,
                false,
                cx,
            )
            .icon(glyph::PREVIEW)
            .description("Open it from there with one click"),
        )
        // Right under the preview: the rows below serve both switches.
        .row(
            switch_card(
                model,
                "screenshots.preview_errors",
                "Also when something goes wrong",
                |s| s.screenshots.preview_errors,
                |s, v| s.screenshots.preview_errors = v,
                false,
                cx,
            )
            .dependent()
            .description(
                "Not copied or saved, all black, or a recording with a problem; even with the \
                 preview off",
            ),
        )
        .row_if(
            SettingsCard::new("screenshots.notification.card", "Preview style")
                .dependent()
                .disabled(!previews)
                .description(style_line)
                .child(select_control(
                    model,
                    "screenshots.notification",
                    "Preview style",
                    &NOTIFICATIONS,
                    sh.notification,
                    |s, v| s.screenshots.notification = v,
                    None,
                    None,
                    !previews,
                )),
            previews,
        )
        .row_if(
            // Windows' priority list lets an app through Do Not Disturb with a plain
            // notification; an "urgent" one would carry a "!".
            SettingsCard::new(
                "screenshots.notification_priority.card",
                "Show during Do Not Disturb",
            )
            .dependent()
            .disabled(!previews)
            .description(priority_line)
            .wrap_description()
            .child(
                PushButton::new("notification-settings")
                    .label("Open Windows settings")
                    .trailing(glyph::OPEN_OUT)
                    .disabled(!previews)
                    .test_selector(setting_selector("screenshots.notification_priority"))
                    .on_click({
                        let model = model.clone();
                        move |_, _, cx| {
                            model.update(cx, |m, cx| m.open_priority_settings(cx));
                        }
                    }),
            ),
            // Do Not Disturb holds back Windows' notifications; the card is Facet's own.
            previews && !card_style,
        )
        .row_if(
            SettingsCard::new("screenshots.preview_seconds.card", "Preview time")
                .dependent()
                .disabled(!(previews && card_style))
                .description("How long the card in the corner stays")
                .child(select_control(
                    model,
                    "screenshots.preview_seconds",
                    "Preview time",
                    &PREVIEW_SECONDS,
                    sh.preview_seconds,
                    |s, v| s.screenshots.preview_seconds = v,
                    None,
                    odd_seconds,
                    !(previews && card_style),
                )),
            previews && card_style,
        )
        .into_any_element()
}
