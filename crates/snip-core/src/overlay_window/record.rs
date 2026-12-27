//! The overlay's video side: the capture bar's Snip and Record switch,
//! the Start bar where the Quick markup toolbar goes, and the zone handed to Core.

use std::borrow::Cow;

use snip_geometry::video::{recording_zone, zone_is_recordable};
use snip_geometry::{Mode, Rect, Region, WindowInfo};
use snip_render::{ControlId, ToastKind, capture_bar};

use super::extractor::ToastOn;
use super::{OverlayResult, SessionMode, State, region_bounds};
use crate::record_flow::RecordSelection;

/// The selection modes offered for recording, as Snipping Tool's:
/// Freeform stays in the menu, greyed.
pub(crate) const RECORD_MODES: [Mode; 3] = [Mode::Rectangle, Mode::Window, Mode::FullScreen];
/// Whether the Record side is remembered, as in Snipping Tool: no; the
/// overlay opens on Snip unless a Record entry point opened it.
pub(crate) const REMEMBER_RECORD_SIDE: bool = false;
/// The note when the zone is too small to record (below [`zone_is_recordable`]).
pub(crate) const SELECT_BIGGER: &str = "Select a bigger area";

/// The mode the overlay opens in on its Record side: Freeform becomes Rectangle.
pub(crate) fn record_mode(mode: Mode) -> Mode {
    if RECORD_MODES.contains(&mode) {
        mode
    } else {
        Mode::Rectangle
    }
}

/// What a selection records: the window picked in Window mode, otherwise the zone with the
/// monitors' rectangles (Core clips it to the one holding most of it). `None` when the
/// part that would be recorded fails [`zone_is_recordable`].
pub(crate) fn record_selection(
    region: &Region,
    mode: Mode,
    window: Option<&WindowInfo>,
    monitors: Vec<Rect>,
) -> Option<RecordSelection> {
    if let (Mode::Window, Some(w)) = (mode, window) {
        // Graphics Capture records the whole window, parts off the screen too: its own
        // bounds decide, not the part of it on the desktop.
        return zone_is_recordable(w.bounds.size()).then_some(RecordSelection::Window {
            hwnd: w.id,
            bounds: w.bounds,
        });
    }
    let bounds = region_bounds(region);
    let (_, part) = recording_zone(bounds, &monitors)?;
    zone_is_recordable(part.size()).then_some(RecordSelection::Zone {
        zone: bounds,
        monitors,
    })
}

/// Whether recording `selection` from an overlay opened over `full_screen_app` should set
/// `quiet_game = true` on the job (suppressing topmost chrome over the full-screen app's
/// monitor).
pub(super) fn selection_is_quiet_game(
    selection: &RecordSelection,
    full_screen_app: Option<Option<Rect>>,
) -> bool {
    let Some(fs_monitor) = full_screen_app else {
        return false;
    };
    match selection {
        RecordSelection::Zone { zone, monitors } => match fs_monitor {
            Some(mon) => {
                recording_zone(*zone, monitors).and_then(|(i, _)| monitors.get(i).copied())
                    == Some(mon)
            }
            None => true,
        },
        RecordSelection::Window { bounds, .. } => match fs_monitor {
            Some(mon) => bounds.intersect(&mon).is_some(),
            None => true,
        },
    }
}

impl State {
    /// Snip (`video` false) or Record chosen on the capture bar's switch: the bar is made
    /// again for that side, Freeform becomes Rectangle on the Record side, and the toolbar
    /// beside a selection morphs into the Start bar (or back to Quick markup's on Snip).
    ///
    /// Switching to Video cancels any active Scan text scan and hides ink drawings (preserving
    /// them if the user switches back to Photo). Switching Video -> Photo with Quick markup
    /// off clears any standing selection so no orphan selection remains without a toolbar.
    pub(super) fn switch_video(&mut self, video: bool) {
        let available = self.video_available;
        if self.unified_overlay {
            return;
        }
        let next_mode = match self.session.as_ref() {
            None => return,
            Some(_) if !available => {
                self.redraw();
                return;
            }
            Some(s) => match &s.mode {
                SessionMode::Snip {
                    quick_markup,
                    unified_overlay: false,
                } if video => SessionMode::Record {
                    instant_record: false,
                    saved_quick_markup: *quick_markup,
                },
                SessionMode::Record {
                    saved_quick_markup,
                    instant_record: false,
                } if !video => SessionMode::Snip {
                    quick_markup: *saved_quick_markup,
                    unified_overlay: false,
                },
                SessionMode::Snip { .. } | SessionMode::Record { .. } => {
                    self.redraw();
                    return;
                }
                SessionMode::Extractor { .. } | SessionMode::Picker { .. } => return,
            },
        };
        if video {
            self.cancel_scan();
        }
        let Some(s) = &mut self.session else { return };
        let quick_markup_for_bar = match &next_mode {
            SessionMode::Snip { quick_markup, .. } => *quick_markup,
            SessionMode::Record {
                saved_quick_markup, ..
            } => *saved_quick_markup,
            _ => false,
        };
        #[cfg(feature = "scrolling")]
        if video {
            s.photo_scrolling = s.bar.scrolling();
        }
        s.mode = next_mode;
        let mode = if video {
            record_mode(s.selection.mode())
        } else {
            let photo = s.selection.mode();
            #[cfg(feature = "scrolling")]
            let photo = s.photo_choice.unwrap_or(photo);
            photo
        };
        let monitor = self
            .windows
            .get(s.bar_window)
            .map(|w| w.monitor.clone())
            .or_else(|| self.layout.monitors().first().cloned());
        if let Some(monitor) = monitor {
            s.bar = capture_bar(
                &monitor,
                mode,
                quick_markup_for_bar,
                available,
                video,
                self.text.enabled(),
            )
            .with_tool_keys(&self.tool_keys, &monitor);
            #[cfg(feature = "scrolling")]
            if !video && s.photo_scrolling {
                s.bar.set_scrolling();
                s.selection.set_mode(Mode::Rectangle);
            }
            s.bar.hover(s.last_pointer);
        }
        if video {
            s.markup.set_scan_text(false);
        }
        s.markup.set_video(video);
        s.markup
            .set_record_action(s.mode.record_action(available, mode));
        s.markup.toolbar = None;
        s.markup.close_flyout();
        s.magnetic.end_drag();
        let mode = s.bar.mode;
        #[cfg(feature = "scrolling")]
        {
            let resume_zones = video && s.scroll.is_some();
            self.sync_scrolling(false);
            if resume_zones {
                self.begin_zones();
                self.refresh_zone();
            }
        }
        let Some(s) = self.session.as_mut() else {
            return;
        };
        if mode != s.selection.mode() {
            let outcome = s.selection.set_mode(mode);
            self.apply(outcome);
            return;
        }
        if let Some(bounds) = s.selection.region().map(region_bounds) {
            if video || s.keeps_selection() {
                s.markup
                    .set_picked_window(s.selection.picked_window().map(|w| w.bounds));
                s.markup.place_toolbar(&self.layout, bounds);
            } else {
                let _ = s.selection.clear_any();
            }
        }
        self.redraw();
    }

    /// Start (or Enter) on the Record side: with a zone big enough, it closes with the zone
    /// for Core, fading out only when the recording counts down ([`super::fade::fades_out`]);
    /// with one too small, the bar's note says so and the overlay stays.
    ///
    /// The windows' capture exclusion is left alone. They used to be set to
    /// `WDA_EXCLUDEFROMCAPTURE` here while shown, hidden, then set back to
    /// `WDA_NONE`: after that, other programs' XAML pop-ups (Windows Terminal's new-tab
    /// menu, File Explorer's address bar list) no longer opened until Facet ended. The
    /// warm-up did the same toggle around its hidden show, with the
    /// same symptom; a capture that never toggles it leaves the pop-ups working.
    pub(super) fn start_recording(&mut self) {
        let Some(token) = self.guard_commit_result() else {
            return;
        };
        let Some(s) = &mut self.session else { return };
        let Some(region) = s.selection.region().cloned() else {
            return;
        };
        let monitors = self.layout.monitors().iter().map(|m| m.bounds).collect();
        // The window picked, only while the zone is still its rectangle (a handle or a
        // move since makes it a zone again).
        let picked = record_selection(
            &region,
            s.selection.mode(),
            s.selection.picked_window(),
            monitors,
        );
        let Some(selection) = picked else {
            if matches!(
                s.mode,
                SessionMode::Record {
                    instant_record: true,
                    ..
                }
            ) {
                // Any mode: a window picked stays picked otherwise, and the next click
                // picks nothing.
                let _ = s.selection.clear_any();
            }
            self.show_toast(ToastKind::Note, Cow::Borrowed(SELECT_BIGGER), ToastOn::Bar);
            return;
        };
        let quiet_game = selection_is_quiet_game(&selection, s.full_screen_app);
        let from_start_bar = matches!(
            s.mode,
            SessionMode::Record {
                instant_record: false,
                ..
            }
        );
        let is_window = matches!(selection, RecordSelection::Window { .. });
        // A window's record bar goes by the whole window, as the helper places it.
        let recorded = match &selection {
            RecordSelection::Window { bounds, .. } => *bounds,
            RecordSelection::Zone { .. } => region_bounds(&region),
        };
        let morph_target = (!quiet_game && s.markup.shown_toolbar().is_some()).then(|| {
            s.markup
                .record_bar_target(&self.layout, recorded, is_window)
        });
        self.record_from_start_bar = from_start_bar;
        self.record_quiet_game = quiet_game;
        // Quiet game recordings hide the Countdown window, so skip the 3-2-1 countdown and
        // hide the overlay at once instead of waiting invisibly for 3 seconds.
        self.record_countdown_override = quiet_game.then_some(false);
        self.finish_record_handoff(OverlayResult::Record(selection), morph_target, token);
    }

    /// A sound switch of the Start bar (`id`) was clicked: it turns over, the job made at
    /// Start records with it, and Core writes it to the settings
    /// ([`super::Overlay::take_record_sound_change`]).
    pub(super) fn toggle_record_sound(&mut self, id: ControlId) {
        let mut changed = self.record_sound_changed.unwrap_or_default();
        let (on, choice) = match id {
            ControlId::RecSystemSound => (&mut self.record_sound.0, &mut changed.system_sound),
            ControlId::RecMicrophone => (&mut self.record_sound.1, &mut changed.microphone),
            _ => return,
        };
        *on = !*on;
        *choice = Some(snip_ipc::AudioChoice::now(*on));
        self.record_sound_changed = Some(changed);
        let (system_sound, microphone) = self.record_sound;
        if let Some(s) = &mut self.session {
            s.markup.set_record_sound(system_sound, microphone);
        }
        self.redraw();
    }

    /// A control of the video side was clicked: true when it was one.
    pub(super) fn activate_video(&mut self, id: ControlId) -> bool {
        match id {
            ControlId::Photo => self.switch_video(false),
            ControlId::Video => self.switch_video(true),
            ControlId::RecStart | ControlId::RecordSelection => self.start_recording(),
            ControlId::RecSystemSound | ControlId::RecMicrophone => self.toggle_record_sound(id),
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn a_zone_whose_recorded_part_is_too_small_is_not_started() {
        let monitors = vec![r(0, 0, 1920, 1080), r(1920, 0, 3840, 1080)];
        // 10 pixels on the left monitor, 400 on the right: the right part is recorded.
        let wide = Region::Rect(r(1910, 0, 2320, 300));
        assert!(record_selection(&wide, Mode::Rectangle, None, monitors.clone()).is_some());
        let thin = Region::Rect(r(100, 100, 115, 400));
        assert_eq!(
            record_selection(&thin, Mode::Rectangle, None, monitors),
            None
        );
    }
}
