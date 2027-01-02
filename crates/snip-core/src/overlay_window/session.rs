//! What one opening knows and answers about itself.

use super::*;

/// Scan text on a session's selection. The words themselves are the
/// overlay's [`TextActions`]', which outlive the session.
#[derive(Default)]
pub(super) struct Scan {
    /// The selection the words are read from: any change of it drops them.
    pub(super) region: Option<Region>,
    /// The selection's pixels on their way to the recogniser.
    pub(super) reading: Option<scan::ScanRead>,
    /// What the editor's scan keeps too: the picture's origin (the region's top-left), the
    /// words selected, the chip hovered, a Quick redact waiting.
    pub(super) shared: ScanState,
    /// The chips of the QR codes found, one per code in the order found, on the screen,
    /// in a row by the toolbar ([`place_chips`]).
    pub(super) chips: Vec<Chip>,
    /// Each chip's code, on the screen.
    pub(super) codes: Vec<Rect>,
    /// Drawing and pen setting the current scan's chips were made for.
    pub(super) chips_for: Option<(u64, bool)>,
    /// The chip under the pointer, by its place in `chips`: its code is outlined.
    pub(super) chip_over: Option<usize>,
    /// The scan found words: a press outside the selection is held back, as after drawing.
    pub(super) words: bool,
}

/// What a right-click started over from, while Ctrl+Z can still bring it back.
pub(super) struct StartedOver {
    pub(super) selection: Selection,
    pub(super) markup: Markup,
    /// The words the selection's scan had found, and the scan: they come back with it.
    pub(super) words: Option<(TextState, Scan)>,
}

impl Scan {
    /// A new scan's: nothing read or found yet; the highlights repaint.
    pub(super) fn cleared(&self) -> Scan {
        Scan {
            shared: self.shared.cleared(),
            ..Scan::default()
        }
    }
}

pub(super) fn invalidate_analysis(
    magnetic: &mut MagneticState,
    scan: &mut Scan,
    text: &mut TextActions,
    bounds: Rect,
) -> bool {
    magnetic.invalidate_pixels();
    // A replacement may cover more than the pointer, even a whole HDR monitor.
    // A deferred scan has no old pixels, so let its first read go ahead.
    if matches!(scan.reading, Some(scan::ScanRead::Pending(_)))
        || !scan
            .region
            .as_ref()
            .is_some_and(|r| r.bounds().intersect(&bounds).is_some())
    {
        return false;
    }
    text.cancel();
    *scan = scan.cleared();
    true
}

impl SessionMode {
    /// Whether this mode is the Record (video) side.
    pub(super) fn is_recording(&self) -> bool {
        matches!(self, SessionMode::Record { .. })
    }

    /// The active colour picker, if any.
    pub(super) fn picker(&self) -> Option<&Picker> {
        match self {
            SessionMode::Picker { picker, .. } => Some(picker),
            _ => None,
        }
    }

    /// Whether the standing overlay toolbar includes "Start recording".
    pub(super) fn record_action(&self, video_available: bool, mode: Mode) -> RecordAction {
        match self {
            SessionMode::Snip {
                unified_overlay: true,
                ..
            } if video_available && mode != Mode::Freeform => RecordAction::Available,
            _ => RecordAction::Hidden,
        }
    }
}

impl Session {
    pub(super) fn start_entrance(&mut self, now: Instant) -> bool {
        self.stage = if self.animations {
            Stage::Entering { since: now }
        } else {
            Stage::Settled
        };
        !self.animations
    }

    pub(super) fn ctrl_by_hand(&self, magnifier: MagnifierMode, mouse_ctrl: bool) -> bool {
        if magnifier == MagnifierMode::Off {
            mouse_ctrl
        } else {
            self.ctrl.held()
        }
    }

    pub(super) fn prepare_snap(
        &mut self,
        layout: &Layout,
        test_mode: bool,
        snapshot: fn() -> Vec<WindowInfo>,
    ) {
        self.magnetic
            .ensure_window_rects(layout, test_mode, snapshot);
        if let Some(frozen) = self.frozen.as_ref() {
            self.magnetic.start_pixels(frozen, layout.virtual_bounds());
        }
        self.magnetic.poll_pixels(test_mode);
    }

    /// True when this session is bound to a verified full-screen game (or opened under an
    /// unverified full-screen game check) and must run under the fail-closed foreground state
    /// machine. Ordinary desktop sessions return `false`.
    pub(super) fn is_game_session(&self) -> bool {
        self.restore_over_game
            || self.full_screen_game.is_some()
            || self.open_full_screen_app.1
            || self.game_check_unverified
    }

    /// Permanently revokes permission to restore foreground back to `shown_over` (e.g. after
    /// a confirmed foreign switch or when opening a modal Save As dialog).
    pub(super) fn revoke_restore(&mut self) {
        self.restore_allowed = false;
        self.shown_over = 0;
    }

    /// Whether this session is on the Snip (screenshot) side.
    pub(super) fn is_snip(&self) -> bool {
        matches!(self.mode, SessionMode::Snip { .. })
    }

    pub(super) fn copy_action(&self, shift: bool) -> fn(Region, Option<Document>) -> OverlayResult {
        if self.is_snip() && self.markup.copy_as_png_file(shift) {
            OverlayResult::CopyPngFile
        } else {
            OverlayResult::Copy
        }
    }

    /// Whether this session is on the Record (video) side.
    pub(super) fn is_recording(&self) -> bool {
        self.mode.is_recording()
    }

    /// Whether this session is in Text extractor mode.
    pub(super) fn is_extractor(&self) -> bool {
        matches!(self.mode, SessionMode::Extractor { .. })
    }

    /// The Text extractor's switches when in Text extractor mode.
    pub(super) fn extractor_options(&self) -> Option<ExtractorOptions> {
        match &self.mode {
            SessionMode::Extractor { options, .. } => Some(*options),
            _ => None,
        }
    }

    /// Mutable access to the Text extractor's switches when in Text extractor mode.
    pub(super) fn extractor_options_mut(&mut self) -> Option<&mut ExtractorOptions> {
        match &mut self.mode {
            SessionMode::Extractor { options, .. } => Some(options),
            _ => None,
        }
    }

    /// Whether Back or Esc in Text extractor returns to a saved Snip session.
    pub(super) fn can_return_to_snip(&self) -> bool {
        matches!(
            self.mode,
            SessionMode::Extractor {
                return_to_snip: Some(_),
                ..
            }
        )
    }

    /// Whether the colour picker currently replaces the capture bar.
    pub(super) fn is_picker(&self) -> bool {
        matches!(self.mode, SessionMode::Picker { .. })
    }

    /// The active colour picker, if any.
    pub(super) fn picker(&self) -> Option<&Picker> {
        self.mode.picker()
    }

    /// Whether the colour picker was opened by its own key, with no capture bar to go back
    /// to ([`Picker::can_return`]).
    pub(super) fn picker_by_key(&self) -> bool {
        self.picker().is_some_and(|p| !p.can_return)
    }

    /// Mutable access to the active colour picker, if any.
    pub(super) fn picker_mut(&mut self) -> Option<&mut Picker> {
        match &mut self.mode {
            SessionMode::Picker { picker, .. } => Some(picker),
            _ => None,
        }
    }

    /// [`Session::picker_mut`], with the frozen screen it reads.
    pub(super) fn picker_and_frozen(&mut self) -> Option<(&mut Picker, Option<&Frozen>)> {
        match &mut self.mode {
            SessionMode::Picker { picker, .. } => Some((picker, self.frozen.as_ref())),
            _ => None,
        }
    }

    /// Use a pause in a drag to queue the GPU copy. No mapping, clipboard access or
    /// extra wake-up here. A mouse reporting at 125 Hz can stand still for 8 ms
    /// between moves, so wait longer before spending a staging texture. Limit the
    /// speculative copy to 1 MiB of pixels and bound the height even for thin drags.
    pub(super) fn prepare_drag_read(&mut self, now: Instant) {
        let Some(rect) = self.selection.dragging_rect().filter(|r| {
            matches!(
                self.mode,
                SessionMode::Snip {
                    quick_markup: false,
                    unified_overlay: false
                }
            ) && self.selection.drag_counts()
                && r.width() <= 512
                && r.height() <= 512
        }) else {
            self.drag_read = None;
            return;
        };
        match &self.drag_read {
            Some(DragRead::Tried(r, _)) if *r == rect => return,
            Some(DragRead::Still(r, since)) if *r == rect => {
                if now.duration_since(*since) < Duration::from_millis(10) {
                    return;
                }
            }
            _ => {
                self.drag_read = Some(DragRead::Still(rect, now));
                return;
            }
        }
        if let Some(frozen) = &self.frozen
            && let Some(read) = DragRead::start(frozen, &Region::Rect(rect), &mut self.drag_read)
        {
            self.drag_read = Some(DragRead::Tried(rect, read.ok()));
        }
    }

    /// Whether Quick mark-up is currently enabled (only possible in Snip mode).
    #[cfg(test)]
    pub(super) fn quick_markup(&self) -> bool {
        matches!(
            self.mode,
            SessionMode::Snip {
                quick_markup: true,
                ..
            }
        )
    }

    /// Whether a finished screenshot selection stays standing with handles and the markup
    /// toolbar: Quick mark-up or combined capture mode in Snip mode, and as long as
    /// something is drawn. Quick markup turned off then counts for the next picture: this
    /// one never goes out by itself, without what the drawing hides.
    pub(super) fn keeps_selection(&self) -> bool {
        matches!(
            self.mode,
            SessionMode::Snip {
                quick_markup,
                unified_overlay,
            } if quick_markup || unified_overlay || self.markup.has_drawing()
        )
    }
}

/// A failed allocation is retried at confirm only, never on every stationary frame.
pub(super) enum DragRead {
    Still(Rect, Instant),
    Tried(Rect, Option<Readback>),
}

impl DragRead {
    /// Start only once every monitor supplying pixels is settled. A later
    /// answer on a different monitor cannot change the confirmed region.
    pub(super) fn start(
        frozen: &Frozen,
        region: &Region,
        prepared: &mut Option<Self>,
    ) -> Option<Result<Readback, snip_capture::CaptureError>> {
        if frozen.clean_pending_in(region.bounds()) {
            return None;
        }
        Some(
            prepared
                .take()
                .and_then(|d| d.for_region(region))
                .map_or_else(|| snip_capture::start_read(frozen, region), Ok),
        )
    }

    /// A final move or a snap at release can change even a stationary drag.
    fn for_region(self, region: &Region) -> Option<Readback> {
        match self {
            Self::Tried(r, read) if *region == Region::Rect(r) => read,
            _ => None,
        }
    }
}

/// Where the dim of an open overlay is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Stage {
    /// The windows are about to show, the dim to rise: it shows at opacity 0.
    Before,
    /// The compositor fades the dim in, from `since` over [`DIM_TIME`].
    Entering { since: Instant },
    /// The dim has risen (or rose at once, with Windows' "Animation effects" off): it shows
    /// at full opacity.
    Settled,
}

/// The colour picker's linear dim fade (over [`PICKER_DIM_TIME`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct PickerDim {
    pub(super) from: f32,
    pub(super) to: f32,
    pub(super) since: Instant,
}

impl PickerDim {
    /// The dim's opacity share at `now` (`0.0..=1.0`).
    pub(super) fn at(&self, now: Instant) -> f32 {
        let raw =
            now.saturating_duration_since(self.since).as_secs_f32() / PICKER_DIM_TIME.as_secs_f32();
        if raw >= 1.0 {
            return self.to;
        }
        self.from + (self.to - self.from) * raw
    }

    /// True while the curve has not reached [`PICKER_DIM_TIME`] yet.
    pub(super) fn running(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.since) < PICKER_DIM_TIME
    }
}

/// The session's current dim opacity share (`0.0..=1.0`) at `now`, accounting for both the
/// entrance stage and any active or settled colour-picker dim fade.
pub(super) fn session_dim_opacity(s: &Session, now: Instant) -> f32 {
    if let Some(pd) = s.picker_dim {
        pd.at(now)
    } else if s.is_picker() {
        0.0
    } else {
        fade::over_opacity(s.stage, now)
    }
}

impl Exit {
    /// The capture bar as it fades out at `now` while held, and its opacity; `None` once
    /// gone, without a hold, or without animations.
    pub(super) fn leaving_at(&self, now: Instant) -> Option<(std::sync::Arc<Bar>, f32)> {
        self.held?;
        let (bar, since) = self.leaving.as_ref()?;
        let opacity = snip_render::quick_leave(now.saturating_duration_since(*since), true)?;
        Some((std::sync::Arc::clone(bar), opacity))
    }

    /// The standing mark-up toolbar morphing into the counting record bar at `now`, plus
    /// whether the morph is still in flight (`true`) or settled at `t = 1.0` awaiting hold
    /// release (`false`).
    pub(super) fn record_morph_at(&self, now: Instant) -> (Option<snip_render::RecordMorph>, bool) {
        if self.held.is_none() {
            return (None, false);
        }
        let Some(m) = self.record_morph.as_ref() else {
            return (None, false);
        };
        let elapsed = now.saturating_duration_since(m.since).as_secs_f32() * 1000.0;
        let t = snip_render::record_morph_share(elapsed);
        let moving = elapsed < snip_render::RECORD_MORPH_MS as f32;
        (
            Some(snip_render::RecordMorph {
                from: std::sync::Arc::clone(&m.from),
                to: std::sync::Arc::clone(&m.to),
                state: m.state,
                t,
            }),
            moving,
        )
    }

    /// The selection frame's fade-out opacity (`1.0 -> 0.0`) at `now` while held during a
    /// recording hand-off, `None` once faded out or without a hold.
    pub(super) fn exiting_marks_fade_at(&self, now: Instant) -> Option<f32> {
        self.held?;
        let since = self.marks_exit?;
        let elapsed = now.saturating_duration_since(since).as_secs_f32() * 1000.0;
        let raw = elapsed / snip_render::MARKS_EXIT_MS as f32;
        if raw >= 1.0 {
            return None;
        }
        Some((1.0 - snip_render::decelerate(raw)).clamp(0.0, 1.0))
    }
}
