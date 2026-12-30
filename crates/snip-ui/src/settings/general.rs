//! General: live status and Pause/Resume summary card, start at sign-in and the tray icon,
//! then Notifications: the preview after a capture or a recording and its style. Those keys
//! live under `[screenshots]` in the settings file, but a saved recording's notice follows
//! them too.

use gpui::{
    AnyElement, App, Entity, InteractiveElement as _, IntoElement as _, ParentElement as _,
    SharedString, Styled as _, div,
};
use snip_settings::Notification;

use super::screenshots::select_control;
use super::{Model, setting_selector, switch_card};
use crate::home::{NOT_RUNNING_TITLE, PAUSE, STARTING, TRY_AGAIN};
use crate::widgets::card::{CardGroup, HeroState, SettingsCard, SummaryCard, section_header};
use crate::widgets::controls::PushButton;
use crate::widgets::icon::glyph;
use crate::widgets::motion::InlineReveal;

/// The summary card's line while Facet isn't running (the InfoBar's message, as a card's
/// line: no full stop).
pub(crate) const NOT_RUNNING_LINE: &str = "Its keys won\u{2019}t work until it starts";

/// The start-at-sign-in switch's title.
pub(crate) const START_AT_SIGN_IN: &str = "Start at sign-in";
/// Its description (on the welcome page too).
pub(crate) const START_AT_SIGN_IN_DESCRIPTION: &str = "So the shortcuts work from the start";
/// The line while Task Manager's Startup apps has Facet turned off.
pub(crate) const START_AT_SIGN_IN_OFF_IN_WINDOWS: &str =
    "Disabled in Task Manager\u{2019}s Startup apps";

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
pub const PRIORITY_DESCRIPTION_FIRST: &str = "Sends a first notification so Windows lists Facet";

/// What shows after a capture or a recording.
const NOTIFICATIONS: [(Notification, &str); 2] = [
    (Notification::Windows, "Windows notification"),
    (Notification::Card, "Card in the corner"),
];

/// Facet's status for the General summary card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum GeneralState {
    /// Core answered and shortcuts are active.
    Running,
    /// Core answered and shortcuts are paused.
    Paused,
    /// Core is unreachable.
    Down,
    /// Waiting for Core's first answer.
    Connecting,
}

/// Title, subtitle, visual state and test-selector tag for General's summary card.
fn summary_status(
    core_down: bool,
    answered: bool,
    paused: Option<bool>,
) -> (&'static str, &'static str, GeneralState, &'static str) {
    if core_down {
        (
            NOT_RUNNING_TITLE,
            NOT_RUNNING_LINE,
            GeneralState::Down,
            "down",
        )
    } else if !answered {
        (
            "Connecting\u{2026}",
            "Checking Facet\u{2019}s status",
            GeneralState::Connecting,
            "connecting",
        )
    } else if paused == Some(true) {
        (
            "Shortcuts are paused",
            "Shortcuts stay off until you resume them",
            GeneralState::Paused,
            "paused",
        )
    } else {
        (
            "Facet is running",
            "Shortcuts are on",
            GeneralState::Running,
            "running",
        )
    }
}

/// How General's summary card looks in `state`; `None` while connecting, which keeps the
/// state last known.
pub(super) fn hero_state(state: GeneralState) -> Option<HeroState> {
    match state {
        GeneralState::Running => Some(HeroState::Active),
        GeneralState::Paused => Some(HeroState::Paused),
        GeneralState::Down => Some(HeroState::Attention),
        GeneralState::Connecting => None,
    }
}

/// The summary card opening General: Facet's live status and a Pause / Resume action.
fn summary(model: &Entity<Model>, m: &Model) -> AnyElement {
    let (title, subtitle, state, tag) = summary_status(m.core_down, m.answered, m.paused);
    let status = div()
        .truncate()
        .debug_selector(move || setting_selector(&format!("general.summary.{tag}")))
        .child(subtitle)
        .into_any_element();

    let is_paused = m.paused == Some(true);
    let action_model = model.clone();
    // `"Resume shortcuts"` holds the button's width constant while `swaps_to` smoothly
    // cross-fades between Pause and Resume without a horizontal layout jump.
    let action = PushButton::new("general.summary.pause")
        .icon(glyph::PLAY)
        .label("Resume shortcuts")
        .swaps_to(glyph::PAUSE, PAUSE, !is_paused)
        .pending(m.paused.is_none())
        .setting_selector("general.summary.pause")
        .on_click(move |_, _, cx| {
            action_model.update(cx, |m, cx| m.set_paused(!is_paused, cx));
        });
    // While Facet isn't running, Try again takes Pause's place (each unfolds where the
    // other folds away) and starts it; while it starts, its words swap to "Starting…" and
    // it greys.
    let down = state == GeneralState::Down;
    // Until Core has answered once, what it says lands at once, as a first frame does.
    let first_answer = !m.answered;
    let start_model = model.clone();
    let retry = PushButton::new("general.summary.start")
        .label(TRY_AGAIN)
        .swaps_to_label(STARTING, m.starting)
        .disabled(m.starting)
        .setting_selector("general.summary.start")
        .on_click(move |_, _, cx| {
            start_model.update(cx, |m, cx| m.start_core(cx));
        });

    SummaryCard::new("general.summary", title)
        .tile(glyph::SETTINGS)
        .state(hero_state(state))
        .setting_selector("general.summary")
        .description(status)
        .line_text(subtitle)
        .child(
            InlineReveal::new("general.summary.start-slot", down, retry)
                .natural_width(160.0)
                .gap(8.0)
                .snap(first_answer),
        )
        .child(
            InlineReveal::new("general.summary.pause-slot", !down, action)
                .natural_width(200.0)
                .gap(8.0)
                .snap(first_answer),
        )
        .into_any_element()
}

impl Model {
    // Only poll a change that is still in flight, and never replay an old click.
    pub(super) fn ask_open_with(&mut self, cx: &mut gpui::Context<Self>) {
        use snip_ipc::{OpenWithState, Reply, Request};
        self.open_with_request += 1;
        let request = self.open_with_request;
        let core = std::sync::Arc::clone(&self.core);
        cx.spawn(async move |model, cx| {
            for attempt in 0..=24 {
                let core = core.clone();
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        core.send(Request::OpenWithStatus {
                            retry: attempt == 0,
                        })
                    })
                    .await;
                let state = match result {
                    Ok(Reply::OpenWith {
                        state: OpenWithState::Pending,
                    }) if attempt == 24 => OpenWithState::Unavailable,
                    Ok(Reply::OpenWith { state }) => state,
                    _ => OpenWithState::Unavailable,
                };
                if !model
                    .update(cx, |m, cx| {
                        if request != m.open_with_request {
                            return false;
                        }
                        if m.open_with != Some(state) {
                            m.open_with = Some(state);
                            cx.notify();
                        }
                        state == OpenWithState::Pending
                    })
                    .unwrap_or(false)
                {
                    break;
                }
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(250))
                    .await;
            }
        })
        .detach();
    }
}

pub(super) fn open_with_line(m: &Model) -> (&'static str, bool) {
    use snip_ipc::OpenWithState::*;
    let on = m.settings().general.open_with;
    let state = m.open_with;
    if on != m.store.saved().general.open_with {
        return ("Saving Open with…", false);
    }
    if m.core_down {
        return ("Facet will apply this setting when it starts", false);
    }
    match (state, on) {
        (Some(Pending), _) => ("Updating Open with…", false),
        (Some(Unavailable), _) => ("Couldn’t check Open with in Windows", true),
        (Some(Failed | Off), true) => ("Saved as on. Windows couldn’t add Facet", true),
        (Some(Failed | On), false) => ("Saved as off. Windows couldn’t remove Facet", true),
        _ => (
            "For pictures and MP4 videos. Your default apps stay the same",
            false,
        ),
    }
}

fn open_with_card(model: &Entity<Model>, cx: &App) -> AnyElement {
    let (line, retry) = open_with_line(model.read(cx));
    let mut card = switch_card(
        model,
        "general.open_with",
        "Show Facet in Open with",
        |s| s.general.open_with,
        |s, v| s.general.open_with = v,
        cx,
    )
    .icon(glyph::FOLDER_OPEN)
    .wrap_narrow()
    .description(line);
    // Adopt the first answer immediately, as the summary card does.
    if model.read(cx).open_with.is_some() {
        card = card.fresh(line);
    }
    if retry {
        let model = model.clone();
        card = card.child(
            PushButton::new("general.open_with.retry")
                .label(TRY_AGAIN)
                .accessible_label("Try updating Open with again")
                .setting_selector("general.open_with.retry")
                .on_click(move |_, _, cx| {
                    model.update(cx, |m, cx| {
                        m.refresh_open_with = true;
                        m.open_with_request += 1;
                        m.open_with = Some(snip_ipc::OpenWithState::Pending);
                        m.ask_status(false, cx);
                        cx.notify();
                    })
                }),
        );
    }
    card.into_any_element()
}

pub(super) fn page(model: &Entity<Model>, cx: &App) -> Vec<AnyElement> {
    let m = model.read(cx);
    vec![
        summary(model, m),
        section_header("Windows integration", false, cx),
        switch_card(
            model,
            "general.start_at_sign_in",
            START_AT_SIGN_IN,
            |s| s.general.start_at_sign_in,
            |s, v| s.general.start_at_sign_in = v,
            cx,
        )
        .icon(glyph::POWER)
        .description(
            // Task Manager's Startup apps can turn the Run entry off behind Facet's back.
            if m.settings().general.start_at_sign_in && m.startup_off == Some(true) {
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
            cx,
        )
        .icon(glyph::TASKBAR)
        .description("Show Facet in the taskbar notification area")
        .into_any_element(),
        open_with_card(model, cx),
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
        "Facet\u{2019}s corner card"
    } else {
        "Stays in Windows\u{2019} notification centre"
    };
    CardGroup::new()
        .row(
            switch_card(
                model,
                "screenshots.preview",
                "Show a preview after a capture or recording",
                |s| s.screenshots.preview,
                |s, v| s.screenshots.preview = v,
                cx,
            )
            .icon(glyph::PREVIEW)
            .description("Open it from there with one click"),
        )
        // Top-level sibling switch under Notifications (never indented as a dependent child
        // row while "Show a preview" is off): the dependent rows below serve both switches.
        .row(
            switch_card(
                model,
                "screenshots.preview_errors",
                "Show a preview for errors",
                |s| s.screenshots.preview_errors,
                |s, v| s.screenshots.preview_errors = v,
                cx,
            )
            .icon(glyph::WARNING)
            .description("Works even when other previews are off"),
        )
        .row_if(
            SettingsCard::new("screenshots.notification.card", "Preview style")
                .wrap_narrow()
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
            .wrap_narrow()
            .child(
                PushButton::new("notification-settings")
                    .label("Open Windows settings")
                    .trailing(glyph::OPEN_OUT)
                    .disabled(!previews)
                    .setting_selector("screenshots.notification_priority")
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
                .wrap_narrow()
                .dependent()
                .tnum()
                .disabled(!(previews && card_style))
                .description("How long the corner card stays")
                .child(
                    select_control(
                        model,
                        "screenshots.preview_seconds",
                        "Preview time",
                        &PREVIEW_SECONDS,
                        sh.preview_seconds,
                        |s, v| s.screenshots.preview_seconds = v,
                        None,
                        odd_seconds,
                        !(previews && card_style),
                    )
                    .tnum(),
                ),
            previews && card_style,
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::NOT_RUNNING_LINE;
    use super::{GeneralState, summary_status};
    use crate::home::NOT_RUNNING_TITLE;

    #[test]
    fn summary_status_covers_connecting_running_paused_and_down() {
        assert_eq!(
            summary_status(false, false, None),
            (
                "Connecting\u{2026}",
                "Checking Facet\u{2019}s status",
                GeneralState::Connecting,
                "connecting"
            )
        );
        assert_eq!(
            summary_status(false, true, Some(false)),
            (
                "Facet is running",
                "Shortcuts are on",
                GeneralState::Running,
                "running"
            )
        );
        assert_eq!(
            summary_status(false, true, Some(true)),
            (
                "Shortcuts are paused",
                "Shortcuts stay off until you resume them",
                GeneralState::Paused,
                "paused"
            )
        );
        assert_eq!(
            summary_status(true, false, None),
            (
                NOT_RUNNING_TITLE,
                NOT_RUNNING_LINE,
                GeneralState::Down,
                "down"
            )
        );
    }
}
