//! Recordings: a summary card for where screen recordings go (the folder, Change, and "…"
//! with the Windows folder and Open folder), as the Screenshots page has it, then the master
//! switch for screen recording and, under it, "Automatically save screen recordings" plus
//! what a recording starts with: sound, then the video, and what follows one the user stopped.
//! While recording is off its settings stay in view, greyed, as text recognition's do.
//! Labels are Snipping Tool's where it has the setting, else
//! Facet's.

use gpui::{AnyElement, App, Entity, IntoElement as _, ParentElement as _, SharedString};
use snip_settings::AfterStop;

use super::screenshots::{FolderCard, folder_card, select_control};
use super::{Model, switch_card};
use crate::widgets::card::{SettingsCard, section_header};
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

pub(super) fn page(model: &Entity<Model>, cx: &App) -> Vec<AnyElement> {
    let m = model.read(cx);
    let r = &m.settings().recording;
    let off = !r.enabled;
    let record_key = super::spaced(&m.settings().shortcuts.record.to_string());
    // `fps` is checked to be 30 or 60 when the file is read; this only keeps the list honest.
    let odd_rate = (!FRAME_RATES.iter().any(|(v, _)| *v == r.fps))
        .then(|| SharedString::from(format!("{} frames/second", r.fps)));

    let custom = !r.folder.is_empty();
    let path = if custom {
        r.folder.clone()
    } else {
        m.recordings_folder().to_owned()
    };
    let folder = folder_card(
        model,
        FolderCard {
            key: "recording.folder",
            path,
            custom,
            // `SettingTitle_AutoSaveRecordingsLocation`; with auto-save off, as the
            // Screenshots page says it.
            line: if r.auto_save {
                "Screen recordings save here".into()
            } else {
                "Auto-save is off: recordings are only copied".into()
            },
            set: |s, folder| s.recording.folder = folder,
            clear: |s| s.recording.folder.clear(),
        },
        cx,
    );

    // `AutoSaveRecordingsToggle`, disabled when screen recording is off.
    let auto_save = switch_card(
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
    .description("Save to the folder above; off copies to the clipboard for 24 hours");

    let enabled = switch_card(
        model,
        "recording.enabled",
        "Screen recording",
        |s| s.recording.enabled,
        |s, v| s.recording.enabled = v,
        false,
        cx,
    )
    .icon(glyph::VIDEO)
    .description(format!(
        "Off hides recording and leaves {record_key} to Windows"
    ));

    // `RecordingWithSystemAudioByDefault`, `RecordingWithMicrophoneByDefault`.
    let system_sound = switch_card(
        model,
        "recording.system_sound",
        "System audio",
        |s| s.recording.system_sound,
        |s, v| s.recording.system_sound = v,
        off,
        cx,
    )
    .icon(glyph::VOLUME)
    .description("Record system audio by default");
    let microphone = switch_card(
        model,
        "recording.microphone",
        "Microphone",
        |s| s.recording.microphone,
        |s, v| s.recording.microphone = v,
        off,
        cx,
    )
    .icon(glyph::MICROPHONE)
    .description("Record microphone audio by default");

    let frame_rate = SettingsCard::new("recording.fps.card", "Frame rate")
        .icon(glyph::SPEED)
        .tnum()
        .disabled(off)
        .description("60 fps is smoother; 30 fps makes smaller files")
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
    let pointer = switch_card(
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
    let countdown = switch_card(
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
    ]
}
