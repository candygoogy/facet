//! Recordings: a summary card for where screen recordings go (the folder, Change, and "…"
//! with the Windows folder and Open folder), as the Screenshots page has it, then the master
//! switch for screen recording and, under it, "Automatically save screen recordings" plus
//! what a recording starts with: sound, then the video, and what follows one the user stopped.
//! While recording is off its settings stay in view, greyed, as text recognition's do.
//! Labels are Snipping Tool's where it has the setting, else
//! Facet's.

use gpui::{AnyElement, App, Entity, IntoElement as _, ParentElement as _, SharedString};
use snip_ipc::AudioChoice;
use snip_settings::{AfterStop, GameHudMode, Settings, Shortcuts};

use super::screenshots::{AUTO_SAVE_OFF, FolderCard, folder_card, select_control};
use super::{Model, switch_card, switch_card_disabled};
use crate::widgets::card::{CardGroup, HeroState, SettingsCard, section_header};
use crate::widgets::icon::glyph;

/// Distinct Segoe Fluent Icons glyph (`View`) for choosing what opens after a recording stops.
const AFTER_RECORDING_GLYPH: &str = "\u{E890}";

/// The frame rates, smoother first (the default).
const FRAME_RATES: [(u8, &str); 2] = [(60, "60 frames/second"), (30, "30 frames/second")];

/// What follows a recording the user stopped, Snipping Tool's way first (the default).
const AFTER_STOP: [(AfterStop, &str); 2] = [
    (AfterStop::Review, "Open it for review"),
    (AfterStop::Notify, "Show a notification"),
];

/// On-screen indicator modes during a full-screen game recording.
const GAME_HUD_MODES: [(GameHudMode, &str); 3] = [
    (GameHudMode::Indicator, "Corner badge"),
    (GameHudMode::Toast, "Start and stop only"),
    (GameHudMode::Off, "Off"),
];

/// The recording shortcut shown in descriptions: the user's extra record key when set,
/// otherwise the primary record shortcut.
pub(super) fn active_record_key(shortcuts: &Shortcuts) -> String {
    match shortcuts.extra_record {
        Some(extra) => super::spaced(&extra.to_string()),
        None => super::spaced(&shortcuts.record.to_string()),
    }
}

/// Description for the selected full-screen game indicator mode.
fn game_hud_description(mode: GameHudMode) -> &'static str {
    match mode {
        GameHudMode::Indicator => {
            "Top-right pill on start and stop, then a corner badge while recording"
        }
        GameHudMode::Toast => "Top-right pill on start and stop, then hide while playing",
        GameHudMode::Off => "No on-screen indicator while recording a game",
    }
}

/// How the Recording summary card looks, and the words at the start of its line: Off while
/// screen recording is off, or while nothing is saved (auto-save off and no game clips kept).
pub(super) fn recording_hero(s: &Settings) -> (HeroState, Option<&'static str>) {
    let r = &s.recording;
    if !r.enabled {
        (HeroState::Off, Some("Screen recording is off"))
    } else if !r.auto_save && !(r.game_mode && r.game_always_save) {
        (HeroState::Off, Some(AUTO_SAVE_OFF))
    } else {
        (HeroState::Active, None)
    }
}

pub(super) fn page(model: &Entity<Model>, cx: &App) -> Vec<AnyElement> {
    let m = model.read(cx);
    let r = &m.settings().recording;
    let off = !r.enabled;
    let show_game_children = r.game_mode;
    // `fps` is checked to be 30 or 60 when the file is read; this only keeps the list honest.
    let odd_rate = (!FRAME_RATES.iter().any(|(v, _)| *v == r.fps))
        .then(|| SharedString::from(format!("{} frames/second", r.fps)));

    let custom = !r.folder.is_empty();
    let (title, path) = m.recordings_folder_display();
    let (state, reason) = recording_hero(m.settings());
    let folder = folder_card(
        model,
        FolderCard {
            key: "recording.folder",
            title,
            path,
            custom,
            state,
            reason,
            set: |s, folder| s.recording.folder = folder,
            clear: |s| s.recording.folder.clear(),
        },
    );

    // `AutoSaveRecordingsToggle`. Beside the folder, as Snipping Tool has it; when
    // auto-save is off and full-screen game mode is on, its game-clips override folds out
    // directly beneath it so all saving choices live together.
    let show_game_save = !r.auto_save && r.game_mode;
    let auto_save = CardGroup::new()
        .row(
            switch_card_disabled(
                model,
                "recording.auto_save",
                "Automatically save screen recordings",
                |s| s.recording.auto_save,
                |s, v| s.recording.auto_save = v,
                off,
                cx,
            )
            .icon(glyph::SAVE)
            .tnum()
            .wrap_description()
            .description("When off, clips are copied and kept in a temporary folder for 24 hours"),
        )
        .row_if(
            switch_card_disabled(
                model,
                "recording.game_always_save",
                "Save full-screen game clips",
                |s| s.recording.game_always_save,
                |s, v| s.recording.game_always_save = v,
                off || !show_game_save,
                cx,
            )
            .dependent()
            .wrap_description()
            .description("Save game clips as well as copying them to the clipboard"),
            show_game_save,
        );

    let enabled = switch_card(
        model,
        "recording.enabled",
        "Screen recording",
        |s| s.recording.enabled,
        |s, v| s.recording.enabled = v,
        cx,
    )
    .icon(glyph::VIDEO)
    .description(m.recording_enabled_description());

    let audio = m.shown_audio();
    let audio_card = |key,
                      title,
                      on: Option<bool>,
                      change: fn(AudioChoice) -> crate::client::Change,
                      description| {
        let card = SettingsCard::new(key, title);
        let Some(on) = on else {
            return card
                .disabled(true)
                .description("Recording setting unavailable");
        };
        let model = model.clone();
        card.disabled(off)
            .description(description)
            .child(super::switch(key, title, on, off, move |value, cx| {
                model.update(cx, |m, cx| m.queue(change(AudioChoice::now(value)), cx));
            }))
    };
    let system_sound = audio_card(
        "recording.system_sound",
        "System audio",
        audio.map(|a| a.system_sound),
        crate::client::Change::SystemSound,
        "Record system audio by default",
    )
    .icon(glyph::VOLUME);
    let microphone = audio_card(
        "recording.microphone",
        "Microphone",
        audio.map(|a| a.microphone),
        crate::client::Change::Microphone,
        "Record microphone audio by default",
    )
    .icon(glyph::MICROPHONE);

    let frame_rate = SettingsCard::new("recording.fps.card", "Frame rate")
        .wrap_narrow()
        .icon(glyph::SPEED)
        .tnum()
        .disabled(off)
        .description("60 fps is smoother. 30 fps makes smaller files")
        .child(
            select_control(
                model,
                "recording.fps",
                "Frame rate",
                &FRAME_RATES,
                r.fps,
                |s, v| s.recording.fps = v,
                None,
                odd_rate,
                off,
            )
            .tnum(),
        );
    let pointer = switch_card_disabled(
        model,
        "recording.pointer",
        "Mouse pointer",
        |s| s.recording.pointer,
        |s, v| s.recording.pointer = v,
        off,
        cx,
    )
    .icon(glyph::MOUSE)
    .description("Shown in recordings");
    let countdown = switch_card_disabled(
        model,
        "recording.countdown",
        "Countdown",
        |s| s.recording.countdown,
        |s, v| s.recording.countdown = v,
        off,
        cx,
    )
    .icon(glyph::STOPWATCH)
    .tnum()
    .description("Show a 3-2-1 countdown before recording starts");
    let after_stop = SettingsCard::new("recording.after_stop.card", "After a recording")
        .wrap_narrow()
        .icon(AFTER_RECORDING_GLYPH)
        .disabled(off)
        .description(if r.after_stop == AfterStop::Notify {
            // The notice is the preview set on the General page.
            "Follows General \u{203a} Notifications"
        } else {
            "Open for review when you stop recording"
        })
        .child(select_control(
            model,
            "recording.after_stop",
            "After a recording",
            &AFTER_STOP,
            r.after_stop,
            |s, v| s.recording.after_stop = v,
            None,
            None,
            off,
        ));

    let game_mode = CardGroup::new()
        .row(
            switch_card_disabled(
                model,
                "recording.game_mode",
                "Instant recording in full-screen games",
                |s| s.recording.game_mode,
                |s, v| s.recording.game_mode = v,
                off,
                cx,
            )
            .icon(glyph::GAME)
            .wrap_description()
            .description(m.recording_game_mode_description()),
        )
        .row_if(
            SettingsCard::new("recording.game_hud.card", "On-screen indicator")
                .wrap_narrow()
                .dependent()
                .disabled(off || !r.game_mode)
                .description(game_hud_description(r.game_hud))
                .child(select_control(
                    model,
                    "recording.game_hud",
                    "On-screen indicator",
                    &GAME_HUD_MODES,
                    r.game_hud,
                    |s, v| s.recording.game_hud = v,
                    None,
                    None,
                    off || !r.game_mode,
                )),
            show_game_children,
        )
        .row_if(
            switch_card_disabled(
                model,
                "recording.game_sound_cue",
                "Audio cue",
                |s| s.recording.game_sound_cue,
                |s, v| s.recording.game_sound_cue = v,
                off || !r.game_mode,
                cx,
            )
            .dependent()
            .description("Play a soft tone when recording starts and stops"),
            show_game_children,
        );

    vec![
        folder,
        enabled.into_any_element(),
        auto_save.into_any_element(),
        section_header("Sound", false, cx),
        system_sound.into_any_element(),
        microphone.into_any_element(),
        section_header("Video", false, cx),
        frame_rate.into_any_element(),
        pointer.into_any_element(),
        countdown.into_any_element(),
        after_stop.into_any_element(),
        section_header("Full-screen games", false, cx),
        game_mode.into_any_element(),
    ]
}

#[cfg(test)]
mod tests {
    use snip_settings::{GameHudMode, Shortcuts};

    use super::{active_record_key, game_hud_description};

    #[test]
    fn active_record_key_prefers_extra_record_when_set() {
        let mut shortcuts = Shortcuts::default();
        assert_eq!(active_record_key(&shortcuts), "Win + Shift + R");

        shortcuts.extra_record = Some("Ctrl+Alt+F10".parse().expect("valid shortcut"));
        assert_eq!(active_record_key(&shortcuts), "Ctrl + Alt + F10");
    }

    #[test]
    fn game_hud_descriptions_match_each_mode() {
        assert_eq!(
            game_hud_description(GameHudMode::Indicator),
            "Top-right pill on start and stop, then a corner badge while recording"
        );
        assert_eq!(
            game_hud_description(GameHudMode::Toast),
            "Top-right pill on start and stop, then hide while playing"
        );
        assert_eq!(
            game_hud_description(GameHudMode::Off),
            "No on-screen indicator while recording a game"
        );
    }
}
