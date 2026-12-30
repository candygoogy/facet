//! Painting the overlay's windows and deciding when each presents its frame.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

use snip_geometry::{Layout, Mode, Point, Rect, RectF, Region, Selection};
use snip_render::marks_leave;
use snip_render::{
    Bar, Changed, Chip, ChipsView, ControlId, DrawingView, Entrance, Footprint, Highlights,
    LensView, MarkupView, Motion, OverlayView, Target, TextView, changed_parts, dim_bands,
    dim_for_theme, footprint, paint_marks, paint_marks_parts, paint_picture, pin_rect_at_zone,
    size_label_at,
};
use snip_win::WinError;

use tracing::{debug, info};

use super::extractor::{
    extraction_moving, extractor_view, notice_view, scan_glow_view, toast_view,
};
use super::fade::{entrance_curve, exit_curve, over_opacity};
use super::hint::glide_crumb;
use super::line::LineLook;
use super::loupe;
use super::misclick::bar_away;
use super::selection_line::SelectionLineDone;

/// How many compositor frames before its commit the entrance's dim curve begins
/// ([`snip_render::Layers::fade_dim_begun`]).
const ENTRANCE_HEAD_START_FRAMES: u32 = 1;

/// The longest the commit that brings the marks waits, on one turn, for their first
/// frame's drawing on the graphics card ([`frame_drawn`]).
pub(super) const UNVEIL_WAIT: Duration = Duration::from_millis(4);

/// How many turns that wait is made before the marks come anyway: the bar of a very busy
/// card shows no later than that, maybe with the layer's old frame for a compositor frame.
pub(super) const UNVEIL_TRIES: u32 = 3;

/// Whether `SNIP_UNVEIL_SKIP`'s value (`None` when unset) opts into skipping `frame_drawn`
/// on clean marks. Off by default so default behaviour preserves `84afcd0f`.
fn unveil_skip_wanted(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_some_and(|v| v == "1")
}

/// Opt-in env switch (`SNIP_UNVEIL_SKIP=1`, builds with test hooks only) to skip `frame_drawn` before unveiling when
/// `Window::marks_clean` proved the previous front buffer is transparent `[0, 0, 0, 0]`, for
/// screen A/B verification. Off by default.
pub(super) fn unveil_skip_enabled() -> bool {
    static SKIP: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SKIP.get_or_init(|| unveil_skip_wanted(snip_win::test_var_os!("SNIP_UNVEIL_SKIP").as_deref()))
}

/// Waits, for at most [`UNVEIL_WAIT`], until the graphics card has drawn the marks' frame
/// that brings them ([`Window::veiled`]): a frame painted whole, its drawing alone
/// ([`Target::mark_drawn`]); one of parts, all the work so far, as `Present1` copies its
/// other pixels on the card. True when it has.
pub(super) fn frame_drawn(target: &mut Target) -> bool {
    match target.wait_for_drawn(UNVEIL_WAIT) {
        Some(done) => done,
        None => target.wait_for_gpu(UNVEIL_WAIT),
    }
}
use super::scan::{place_chips, qr_outline};
use super::{
    Cancel, DIM_TIME, Deferral, EXIT_TIME, Go, PICKER_BAND_MARGIN, PICKER_DIM_TIME, Press, Session,
    SessionMode, Stage, State, Taker, Window, deferred_name, region_bounds,
};
use crate::frame_pacing::FrameTimes;
use crate::frame_trace::{self, TraceKind, TraceRow};
use crate::late_latch;
use crate::text_actions::TextState;
use crate::vblank_guard;

/// The part of an already painted monitor that a settled clean picture changed.
pub(super) fn clean_area(
    shown: bool,
    surface: bool,
    fit: Option<snip_capture::CleanFit>,
) -> Option<Rect> {
    // The first paint and any unpainted earlier change need the whole picture.
    // A swap-chain buffer cannot be assumed to contain the last frame either.
    match fit {
        Some(snip_capture::CleanFit::Pointer([a, b])) if shown && surface => Some(a.union(&b)),
        _ => None,
    }
}

/// Paint the bottom layer. A whole paint returns no subrectangle.
fn paint_bottom(
    picture: &mut Target,
    image: &snip_render::Image,
    origin: Rect,
    part: Option<Rect>,
) -> Result<Option<Rect>, WinError> {
    if let Some(area) = part {
        let size = picture.size();
        if size == origin.size()
            && size == image.size()
            && !area.is_empty()
            && area.size() != size
            && area.left >= 0
            && area.top >= 0
            && area.right as u32 <= size.w
            && area.bottom as u32 <= size.h
        {
            // Both the image and the surface use monitor pixels. BeginDraw may
            // place the update anywhere in its atlas. begin_area handles that offset.
            let result = picture.begin_area(area).and_then(|mut p| {
                p.bitmap(image, area, RectF::from(area));
                p.finish()
            });
            if result.is_ok() {
                return Ok(Some(area));
            }
        }
    }
    // A failed partial update takes the original full-draw path as well.
    let mut p = picture.begin()?;
    p.translate(-origin.left as f32, -origin.top as f32, |p| {
        paint_picture(p, image, origin);
    });
    p.finish()?;
    Ok(None)
}

impl State {
    /// Paints every window and presents it.
    pub(super) fn paint(&mut self) -> Result<(), WinError> {
        self.paint_windows(Taker::Input, |_| true, |_, _, _, _| Go::Always)
    }

    /// Paints the windows while they are still hidden, as a show begins: the picture's
    /// surface keeps this capture's picture once its window shows, so it is painted now, and
    /// the dim's bands are set. Nothing else: a frame a swap chain presents while its window
    /// is hidden is never shown (flip model), so the marks layer paints its first frame once the windows are visible, with no 4K frame of the marks
    /// queued on the graphics card before it.
    pub(super) fn paint_hidden(&mut self) -> Result<(), WinError> {
        self.pictures_only = true;
        let painted = self.paint();
        self.pictures_only = false;
        painted
    }

    /// Paints the windows `pick` chooses, as things are now, and presents them. A window
    /// painted while something moves (the menu opening, a button's look) stays stale, so it
    /// gets the next frame too.
    ///
    /// Each window has two layers and the dim between them ([`Layers`]). The picture is
    /// painted once, when the overlay shows (or its picture changes). The dim is the
    /// compositor's: four bands around the selection's hole ([`dim_bands`]), moved with no
    /// pixel painted, whose opacity it fades in and out by itself (started here, once a
    /// window has presented both layers). Only the marks layer is painted as things change,
    /// and only what changed in it since the frame it last presented
    /// (`IDXGISwapChain1::Present1` with dirty rectangles; Windows copies the rest from that
    /// frame): a pointer move during a drag, or a new highlight in Window mode, repaints
    /// bands along the old and new selection's edges and its label. Its frame is presented
    /// first, then the bands that go with it are committed, at once, so both normally show
    /// in the same compositor frame (DirectComposition commits atomically, but a swap
    /// chain's frames are not part of a commit). A layer where nothing changed is left
    /// alone. The first frame of a layer, and the exit's, repaint everything.
    ///
    /// A selected freeform shape's hole is no rectangle: its dim is painted into the marks
    /// layer instead, frame by frame while it rises; at the exit the marks layer then fades
    /// out with the dim.
    ///
    /// `pick` chooses the windows to look at; of those with something to show, `ready`
    /// tells which present now (it may take their frame signal), given the window's pacing
    /// target ([`Window::pacer`]), whether it has presented since it appeared and
    /// [`Window::signal_taken`], and why ([`Go`]). The others stay stale and get their frame
    /// at their next signal. A signal `ready` takes is tagged with `taker`, the caller's
    /// path ([`Window::took`]), for the log of highlight changes that wait.
    ///
    /// A window whose late-latched frame waits for its time ([`Window::latch`]) presents
    /// nothing until it is due. After each frame of a drag the swap chain's frame statistics
    /// are counted ([`crate::frame_pacing::DragFrames::record_swap`]).
    pub(super) fn paint_windows(
        &mut self,
        taker: Taker,
        mut pick: impl FnMut(&mut Window) -> bool,
        mut ready: impl FnMut(&mut Target, bool, bool, bool) -> Go,
    ) -> Result<(), WinError> {
        self.paint_selected(taker, &mut pick, &mut ready)
    }

    // Each caller supplies a different pair of callbacks. Share the painter
    // across them. Each callback runs at most once per monitor, never per mark.
    #[inline(never)]
    fn paint_selected(
        &mut self,
        taker: Taker,
        pick: &mut dyn FnMut(&mut Window) -> bool,
        ready: &mut dyn FnMut(&mut Target, bool, bool, bool) -> Go,
    ) -> Result<(), WinError> {
        // The paint's start, for the first frame's parts ([`super::FirstParts::prepare_ms`]).
        let mut entered = Some(Instant::now());
        self.refresh_screenshot_pointer()?;
        // The end of the commit that brought the marks ([`super::FirstParts::tail_ms`]).
        let mut tail_from: Option<Instant> = None;
        if let Some(s) = &mut self.session
            && s.markup
                .place_caption_controls(snip_render::ViewTransform::IDENTITY, Some(s.bar.rect))
        {
            s.tip.shown = None;
            s.tip.over = None;
            s.tip.warm = None;
        }
        self.prepare_flyout();
        let now = Instant::now();
        let mut caption_moving = false;
        if let Some(s) = &mut self.session
            && let Some((area, running)) = s.markup.step_caption(now, s.animations)
        {
            for w in &mut self.windows {
                snip_geometry::add_part(&mut w.drawing_dirty, area, snip_draw::CHANGED_PARTS);
            }
            caption_moving = running;
        }
        // What the thread did since the last frame of a fade counted, while that is watched.
        let activity = if crate::turn_watch::on() {
            crate::turn_watch::peek()
        } else {
            crate::turn_watch::Activity::ZERO
        };
        self.messages_give_way(now);
        let frame_driven = self.frame_driven();
        let latch_active = self.latch_active();
        let frame_turns = self.frame_turns;
        let move_at = self.move_at;
        let by_clock = self.move_by_clock;
        let turn = self.turn;
        let trace_on = frame_trace::on();
        let shown_check = self.shown_check;
        let frame_drawn_now = self.frame_drawn;
        let pictures_only = self.pictures_only;
        let lens_at = self.lens_at_time(now);
        // The lens while selecting as this frame shows it (its dim set per window), and the
        // size label's fade as it steps aside for it.
        let mut lens_shown: Option<LensView> = None;
        let mut label_fade: Option<f32> = None;
        // Formatted once when needed (shared between the lens overlap check and the windows).
        let mut size_label: Option<Option<String>> = None;
        let (s, exit, held, record_handoff, leaving, record_morph, morph_moving, marks_fade) =
            if let Some(s) = &mut self.session {
                (s, None, false, false, None, None, false, None)
            } else if let Some(e) = &mut self.exit {
                // Leaving bars, record pill morph and selection-frame fade run while held.
                let leaving = e.leaving_at(now);
                let (record_morph, morph_moving) = e.record_morph_at(now);
                let marks_fade = e.exiting_marks_fade_at(now);
                (
                    &mut e.session,
                    Some(e.from),
                    e.held.is_some(),
                    e.record_handoff,
                    leaving,
                    record_morph,
                    morph_moving,
                    marks_fade,
                )
            } else {
                return Ok(());
            };
        let exiting = exit.is_some();
        if !exiting {
            // The QR chips by the toolbar as it is now: it widens with Scan text's tools.
            place_chips(s, &self.layout);
        }
        // Scan text's words, highlighted in Scan text mode only; the Text extractor's once
        // its glow has shown long enough.
        let words_shown = !s.is_extractor() || s.extraction.shown;
        let text = match (self.text.state(), s.scan.shared.origin) {
            (TextState::Ready { text, lines, .. }, Some(origin))
                if !s.is_recording()
                    && !text.is_empty()
                    && s.markup.scan_text_on()
                    && words_shown =>
            {
                Some((text, lines, origin))
            }
            _ => None,
        };
        let mut marks_sample_at: Option<Instant> = None;
        let (motion, moving, marks_animating) = if exiting {
            let marks_animating = leaving.is_some() || morph_moving;
            let moving = marks_animating || marks_fade.is_some();
            let motion = Motion {
                bar_ghost: leaving.map(|(bar, opacity)| {
                    let e = Entrance {
                        opacity,
                        slide: 1.0,
                    };
                    (bar, e)
                }),
                record_morph,
                exiting_marks_fade: marks_fade,
                ..Motion::SETTLED
            };
            (motion, moving, marks_animating)
        } else {
            let picking = s.is_picker();
            // The copy buttons shown: the bar's, and the QR chips' in Scan text mode.
            let chips: &mut [Chip] = if !s.is_recording() && s.markup.scan_text_on() && !picking {
                &mut s.scan.chips
            } else {
                &mut []
            };
            let copies = chips.iter_mut().map(|c| &mut c.copy);
            s.copied.mark(s.bar.controls.iter_mut().chain(copies), now);
            s.motion.update_chips(chips, now);
            // The first bar rides the overlay's entrance (the marks layer rises with the
            // dim); a bar that replaces it later enters by itself, and so does the colour
            // picker's opened by its key, with no dim to ride.
            // The capture bar leaves during a selection drag and while Quick markup's toolbar
            // has taken over; then it enters again.
            s.motion.set_bar_away(bar_away(s), now);
            if !pictures_only && !s.motion.bar_showing() && !s.motion.bar_left() {
                if s.picker_by_key() {
                    let since = now.checked_sub(s.frame_period).unwrap_or(now);
                    s.motion.bar_enter_from(&s.bar, since);
                    #[cfg(test)]
                    {
                        s.first_bar_paint_at = Some(now);
                    }
                } else {
                    s.motion.bar_at_once(&s.bar);
                }
            }
            let flyout = s.markup.flyout.as_ref().filter(|_| !picking);
            s.motion.set_flyout(flyout, now);
            s.flyout_looks.update(flyout, now);
            s.motion.set_tooltip(s.tip.shown.as_ref(), now);
            s.motion.set_key_tips(s.access.shown.as_ref(), now);
            // The highlights and the chips fade in and out ([`snip_render::TIP`]).
            let highlights = text.map(|(words, lines, origin)| Highlights {
                words: std::sync::Arc::clone(words),
                lines: std::sync::Arc::clone(lines),
                selected: s.scan.shared.selected,
                hovered: s.scan.shared.hovered,
                origin,
            });
            s.motion.set_words(highlights.as_ref(), now);
            s.motion.set_chips(
                (!s.is_recording() && s.markup.scan_text_on() && !picking).then_some(&s.scan.chips),
                now,
            );
            // The Start bar's slot glides to the width of the zone's new size.
            let start_gliding = s.markup.step_start_glide(now, s.motion.enabled());
            s.motion
                .set_toolbar(s.markup.shown_toolbar().filter(|_| !picking), now);
            if !pictures_only {
                s.motion
                    .update(&s.bar, s.markup.shown_toolbar().filter(|_| !picking), now);
            }
            // The lens while selecting follows its pixel with no easing; it grows out of it
            // and back, and zooms.
            s.lens.show(lens_at, now);
            lens_shown = lens_view(s, &self.layout, now);
            // The size label fades aside while the lens would cover it.
            let covered = lens_shown.filter(|_| s.lens.shown()).is_some_and(|l| {
                let text = size_label.get_or_insert_with(|| format_size_label(&s.selection));
                text.as_deref().is_some_and(|text| {
                    label_covered(&s.selection, text, &l, s.bar.scale_percent, &self.layout)
                })
            });
            s.label_shown.set(!covered, now);
            label_fade = match s.label_shown.at(now) {
                Some(a) => Some(a.opacity),
                None if s.label_shown.shown() => None,
                None => Some(0.0),
            };
            let lens_moving = s.lens.running(now) || s.label_shown.running(now);
            let mut motion = s.motion.motion(now);
            s.flyout_looks.add_to(&mut motion, now);
            let looks_moving = s.flyout_looks.running(now);
            // The selection's marks set off after what the selection shows now; nothing
            // reads them back. The colour picker shows none of them, and the Text
            // extractor's thin outline stands still. Sampled one refresh ahead, and never
            // twice at one moment for two compositor frames ([`marks_times`]).
            let last_marks = s.last_marks_at.map(|(at, turn)| (at, turn == frame_turns));
            let (marks_update_at, marks_at) = marks_times(now, last_marks, s.marks_lead);
            s.marks_motion
                .update(&s.selection, s.bar.scale_percent, marks_update_at);
            let marks_shown = !picking && !s.is_extractor();
            let marks_moving = if marks_shown {
                let (marks, moving) = s.marks_motion.motion_and_running(marks_at);
                motion.marks = marks;
                marks_sample_at = Some(marks_at);
                moving
            } else {
                false
            };
            // The size label fades in when it first shows, and aside for the lens.
            if let Some(o) = motion.marks.label_fade {
                label_fade = Some(label_fade.unwrap_or(1.0) * o);
            }
            let magnetic_moving = !picking
                && (s.magnetic.step_visuals(now, s.animations)
                    || s.magnetic.pulse_running(now, s.animations));
            // The key-opened picker's first pixels, read without waiting: its magnifier shows
            // from the frame they are in by, on every monitor it may be on.
            if let SessionMode::Picker { picker, .. } = &mut s.mode
                && picker.poll(&self.layout)
            {
                super::picker::show_live(s);
                for w in &mut self.windows {
                    w.stale = true;
                }
            }
            if s.picker_leaving
                .as_ref()
                .is_some_and(|fade| !fade.running(now))
            {
                s.picker_leaving = None;
            }
            let magnifier_moving = s.picker_leaving.is_some()
                || s.mode.picker().is_some_and(|p| p.magnifier_moving(now));
            let bar_moving = s.motion.running_without_hint(now);
            let marks_needs_swap = marks_moving
                && (motion.marks.ghost.is_some()
                    || motion.marks.label_fade.is_some()
                    || motion.marks.closing.is_some());
            let marks_animating = caption_moving
                || bar_moving
                || lens_moving
                || looks_moving
                || marks_needs_swap
                || start_gliding
                || magnetic_moving
                || magnifier_moving;
            (motion, marks_animating || marks_moving, marks_animating)
        };
        // The Text extractor's glow turns on while it is held after the overlay closed;
        // once the fade starts it stands still and leaves with the marks, with no frames.
        let extract_moving = (!exiting || held) && extraction_moving(s, now);
        let moving = moving || extract_moving;
        let marks_animating = marks_animating || extract_moving;
        // The fade each window starts once it has presented both layers.
        let curve = match (exit, s.stage) {
            (Some(_), _) if held => None,
            (Some(from), _) => Some(exit_curve(from)),
            (None, Stage::Entering { .. }) => Some(entrance_curve()),
            _ => None,
        };
        let fade_length = if exiting { EXIT_TIME } else { DIM_TIME };
        // How far the dim has got: a dim painted into the marks layer is painted that dark.
        // At the exit the marks layer falls with the dim on the compositor, so it is
        // painted at full strength then; at the entrance the marks are there at once (the
        // capture bar, as Snipping Tool's), so a painted dim follows the rising dim.
        let risen = if exiting {
            1.0
        } else {
            over_opacity(s.stage, now)
        };
        let rising = !exiting && matches!(s.stage, Stage::Entering { .. });
        // While the colour picker is open, the screen shows undimmed with the picker's bar
        // and magnifier only: the selection, its toolbar and the drawing wait unseen.
        let picker = s.mode.picker();
        let picking = picker.is_some();
        let selection = picker.map_or(&s.selection, |p| &p.blank);
        let strip = s.markup.shown_toolbar().filter(|_| !exiting && !picking);
        // In an open flyout its item has the focus, else a bar's button.
        let focus = s
            .markup
            .flyout
            .as_ref()
            .and(s.flyout_focus)
            .or(s.focus)
            .filter(|_| !exiting);
        let text = text.map(|(words, lines, origin)| TextView {
            words,
            lines,
            selected: s.scan.shared.selected,
            hovered: s.scan.shared.hovered,
            origin,
            revision: s.scan.shared.revision,
        });
        // Its QR codes' chips, in Scan text mode only (never over the colour picker, which
        // shows none of Quick markup's part). The fields, not `s`: it changes meanwhile.
        let chips = Some(ChipsView {
            chips: if !s.mode.is_recording() && s.markup.scan_text_on() {
                &s.scan.chips
            } else {
                &[]
            },
            hovered: s.scan.shared.chip_hover,
            outline: qr_outline(s),
        });
        // Quick markup's part, the same for every window but for what its drawing changed
        // since that window's last frame (set per window below). Nothing of it at the exit.
        let extractor = extractor_view(s, &self.text, now, exiting);
        let sel_extractor = extractor.filter(|_| !picking);
        // Scan text's glow round the selection while a slow scan reads it.
        let scan_glow = scan_glow_view(s, now).filter(|_| !exiting);
        // A message's toast beside its bar (the picker's while picking, its toolbar hidden);
        // not at the exit.
        let toast = toast_view(
            s.toast.as_ref(),
            s.bar.rect,
            s.markup
                .shown_toolbar()
                .filter(|_| !picking)
                .map(|t| t.rect),
            s.selection.region().map(region_bounds),
            s.animations,
            &self.layout,
            now,
        )
        .filter(|_| !exiting);
        // The lasting notice under the capture bar: a window that hides itself from
        // screenshots, or Window mode with no window to pick.
        let notice = notice_view(
            s.notice.as_ref(),
            s.bar.rect,
            s.animations,
            &self.layout,
            now,
        )
        .filter(|_| !exiting && !picking);
        let show_drawing = !s.mode.is_recording();
        let markup_now = || {
            if exiting {
                return MarkupView {
                    extractor,
                    ..MarkupView::default()
                };
            }
            if let Some(p) = picker {
                return MarkupView {
                    magnifier: p.view(now),
                    tooltip: s.tip.shown.as_ref(),
                    hint: None,
                    toast,
                    ..MarkupView::default()
                };
            }
            let m = &s.markup;
            MarkupView {
                drawing: show_drawing.then(|| DrawingView {
                    doc: &m.doc,
                    caption_frame: m.caption_frame(),
                    in_progress: m.tools.in_progress(),
                    hidden: m.tools.hidden(),
                    selected: m.selected_object(),
                    handle_scale: m.tools.handle_scale(),
                    revision: m.revision(),
                    dirty: None,
                }),
                flyout: m.flyout.as_ref(),
                pinned_format: m.pinned_format(),
                tooltip: s.tip.shown.as_ref(),
                key_tips: s.access.shown.as_ref(),
                magnifier: s
                    .picker_leaving
                    .as_ref()
                    .and_then(|fade| fade.view(None, now)),
                lens: lens_shown,
                label_fade,
                hint: None,
                text,
                chips: chips.filter(|c| !c.chips.is_empty()),
                extractor,
                scan_glow,
                toast,
                notice,
                snap_guides: s.magnetic.view_guides(now, s.last_pointer, s.animations),
                selection_on_marks: false,
            }
        };
        let mut fades_started: Option<Instant> = None;
        let first_fade = self.windows.iter().all(|w| w.fade.is_none());
        // Window mode (and Rectangle mode's zones) with no button held: what the highlight
        // lights now, to tell the frames that change it.
        let highlight_now = (matches!(selection.mode(), Mode::Window | Mode::Rectangle)
            && s.press.is_none()
            && !exiting)
            .then(|| selection.hover_rect());
        let mut highlight_painted = false;
        let mut latch_cleared = false;
        let mut cooldown_armed = false;
        let monitor_hz = self.monitor_hz;
        // This frame would show a highlight other than the one shown.
        let changes_highlight = matches!(
            (highlight_now, s.highlight_shown),
            (Some(h), Some(shown)) if h != shown
        );
        let base_dim = dim_for_theme(s.dark);
        let picker_factor = s.picker_dim.map_or(1.0, |d| d.at(now));
        let picker_running = s.picker_dim.is_some_and(|d| d.running(now));
        let picker_fading_out = picking
            && s.picker_dim.is_some_and(|d| {
                now.saturating_duration_since(d.since) < PICKER_DIM_TIME + PICKER_BAND_MARGIN
            });
        let window_count = self.windows.len();
        // The zone line, for its one drawer on each window's highlight layer
        // ([`super::Window::put_line`]); none while the colour picker shows.
        let zone = motion.marks.zone.filter(|_| !picking);
        // The hint / zones breadcrumb, rendered on each window's DirectComposition hint layer
        // ([`super::Window::put_hint`]) so fades and wheel steps never paint into `marks`.
        if !exiting && s.hint.is_none() && s.motion.hint_opacity(now).is_none() {
            s.hint_leaving = None;
        }
        let scale = s.bar.scale_percent;
        let is_extractor = s.is_extractor();
        // A zones breadcrumb is pinned to the zone line's current rect at every frame of its
        // spring flight (size-label rule, clamped to the monitor), its offset from the line's
        // corner blending into the landing spot's ([`glide_crumb`]). Its surface paints once
        // for the landing spot (`hint_glide`) and glides by DirectComposition visual offset
        // alone.
        let mut hint_glide: Option<(Rect, Rect)> = None;
        if !exiting
            && let Some(z) = zone
            && let Some((tip, _)) = s.hint.as_mut()
            && tip.crumb.is_some()
        {
            let corner = |r: Rect| Point {
                x: r.left,
                y: r.top,
            };
            let cur_bounds = self.layout.nearest(corner(z.rect)).bounds;
            let target_bounds = self.layout.nearest(corner(z.target)).bounds;
            let (w, h) = (
                tip.rect.right - tip.rect.left,
                tip.rect.bottom - tip.rect.top,
            );
            let start = pin_rect_at_zone(z.rect, w, h, cur_bounds, scale);
            let landing = pin_rect_at_zone(z.target, w, h, target_bounds, scale);
            tip.rect = glide_crumb(
                &mut s.crumb_glide,
                start,
                z.rect,
                z.target,
                landing,
                cur_bounds,
            );
            hint_glide = Some((landing, z.target));
        } else {
            s.crumb_glide = None;
        }
        // Only a breadcrumb's fade-out keeps its painted surface as it is.
        let hint_leaving =
            s.hint.is_none() && s.hint_leaving.as_ref().is_some_and(|t| t.crumb.is_some());
        let hint_want = if exiting {
            None
        } else {
            let opacity = s.motion.hint_opacity(now);
            let tip = s.hint.as_ref().map(|(t, _)| t).or(s.hint_leaving.as_ref());
            tip.zip(opacity)
        };
        let freeze_exit = exiting && !held && !record_handoff;
        let snap_guides_now = (!exiting && !picking)
            .then(|| s.magnetic.view_guides(now, s.last_pointer, s.animations))
            .flatten();
        let want_selection_now = (!pictures_only && !freeze_exit)
            .then(|| {
                snip_render::selection_line_of(
                    selection,
                    &motion,
                    sel_extractor.as_ref(),
                    snap_guides_now,
                    s.accent,
                    exiting,
                )
            })
            .flatten();
        // What every window's frame key shares, hashed once for this pass at the first
        // window that needs a key ([`frame_key_shared`]).
        let mut shared_key: Option<DefaultHasher> = None;
        let mut any_unveiled = false;
        for (index, w) in self.windows.iter_mut().enumerate() {
            if w.image.is_none() || !pick(w) {
                continue;
            }
            let origin = w.monitor.bounds;
            // Once a window enters the `marks` fallback it stays there until the overlay
            // closes; the next capture starts on the compositor line again. If a failure was
            // deferred while `marks` could not present (`fallback_pending`), keep the intact
            // compositor state on a frozen exit and switch into fallback on the first eligible
            // frame where `marks` can present.
            let mut selection_on_marks = w.selection_line.fallback_marks
                || (!freeze_exit && w.selection_line.fallback_pending);
            // The compositor's dim, in window pixels; `None` when the marks layer paints it.
            // On an ordinary exit (`freeze_exit`), dim bands stay frozen at the last displayed
            // geometry right alongside `SelectionLine`, `marks`, `ZoneLine`, and `UnderlayLayer`
            // so a release straight into instant copy (or cancel after an unpresented move)
            // can never split dim and outline on the way out.
            let mut bands = if freeze_exit || selection_on_marks {
                None
            } else if picker_fading_out {
                Some(
                    dim_bands(&s.selection, &motion.marks, origin)
                        .map(|b| b.map(|r| r.translate(-origin.left, -origin.top)))
                        .unwrap_or([Rect::default(); 4]),
                )
            } else if picking {
                Some([Rect::default(); 4])
            } else {
                dim_bands(selection, &motion.marks, origin)
                    .map(|b| b.map(|r| r.translate(-origin.left, -origin.top)))
            };
            let mut bands_due = if freeze_exit {
                false
            } else {
                let wanted =
                    bands.map_or([None; 4], |b| b.map(|r| Some(r).filter(|r| !r.is_empty())));
                w.stack.bands() != wanted
            };
            let mut painted_dim = if freeze_exit {
                w.marks
                    .presented
                    .as_ref()
                    .is_some_and(Footprint::painted_dim)
            } else {
                bands.is_none()
            };
            let mut dim = if picking {
                0.0
            } else if painted_dim {
                base_dim * risen * picker_factor
            } else {
                base_dim
            };
            let mut markup = markup_now();
            markup.selection_on_marks = selection_on_marks;
            // Inside the lens the outside of the selection is as dim as on this window.
            if let Some(l) = &mut markup.lens {
                l.dim = dim;
            }
            let mut key_for = |markup: &MarkupView<'_>, dim| {
                let shared = shared_key.get_or_insert_with(|| {
                    frame_key_shared(
                        selection, &s.bar, strip, markup, focus, &motion, exiting, picking,
                    )
                });
                frame_key_finish(
                    shared,
                    markup.lens.as_ref(),
                    dim,
                    markup.selection_on_marks,
                    &motion.marks,
                )
            };
            let picture_due = !w.picture_shown;
            // At the exit the marks layer keeps its last frame (bars, selection, toolbar,
            // flyout) and the compositor fades it out: no frames of ours. Not
            // while the Text extractor's glow holds the windows: its "Text copied" toast
            // comes in at once over its bar, which fades out meanwhile ([`QUICK_LEAVE`]),
            // so they cross-fade instead of stacking.
            let mut marks_key = next_marks_key(
                pictures_only,
                freeze_exit,
                w.marks.presented.is_some(),
                w.selection_line.fallback_pending,
                w.marks.shown_key,
                || key_for(&markup, dim),
            );
            // A drag's frame painted here, recorded once the bands are committed.
            let mut drag_frame: Option<(Duration, u64, FrameTimes)> = None;
            // A frame of the bar's window painted while the compositor fades the dim (true),
            // or before it (false: it may start the fade), recorded once committed.
            let mut fade_frame: Option<(bool, FrameTimes, i64)> = None;
            // Its times for the frame trace, while that is on ([`crate::frame_trace`]).
            let mut traced: Option<TraceRow> = None;
            // Whether this window's marks layer presented a frame on this pass.
            let mut presented_marks = false;
            // Whether a highlight change was already recorded for this window in the marks pass.
            let mut highlight_recorded = false;
            // For the frame that brings the marks: when its present returned, and its wait
            // for the graphics card on this pass ([`super::FirstParts::layers_ms`]).
            let mut unveil_returned: Option<Instant> = None;
            let mut unveil_waited = Duration::ZERO;
            // A frame the marks layer presents now brings the marks ([`Window::veiled`]);
            // not at the exit, whose fade takes them from where they are, and not while
            // [`Stage::Before`] holds the entrance back for a shell surface to disappear.
            let unveiling = w.veiled && !exiting && s.stage != Stage::Before && shown_check(w.hwnd);
            any_unveiled |= unveiling;
            // Opt-in screen A/B (`SNIP_UNVEIL_SKIP=1`): when `clear_marks()` already flushed
            // a transparent `[0, 0, 0, 0]` front buffer to DWM on the previous exit, Frame 1
            // can unveil right after `Present(0, 0)` without waiting in `frame_drawn`. Default
            // is off, preserving the `frame_drawn` readiness wait from `84afcd0f`.
            let skip_unveil_wait = unveiling && w.marks_clean && (self.unveil_skip)();
            // A frame whose key changed for the compositor's layers alone (the zone line and
            // the light's bands in flight) leaves the marks layer's pixels as they are, in its
            // frame already presented: it needs no frame signal, and its line and bands commit
            // now instead of waiting for the marks layer's display to take its last frame (a
            // crossing into another window right after a flight's frame under a bar's acrylic
            // waited, and came a refresh late: `cargo xtask smooth`, window sweep fast,
            // 2026-12-12). Its signal is taken as before when it is there, left when not.
            let mut ahead: Option<(Footprint, Changed)> = None;
            if marks_key.is_some()
                && !picture_due
                && !exiting
                && !unveiling
                && !(latch_active && w.latch.is_some())
                && w.marks.target.can_present_parts()
                && w.marks.presented.is_some()
            {
                let view = OverlayView {
                    selection,
                    bar: &s.bar,
                    strip,
                    focus,
                    monitor: origin,
                    dim,
                    size_label: size_label
                        .get_or_insert_with(|| format_size_label(selection))
                        .clone(),
                    dark: s.dark,
                    accent: s.accent,
                    motion: &motion,
                    backdrop: &w.backdrop,
                    transparency: s.transparency,
                    exiting,
                    markup,
                };
                let shows = footprint(&view);
                let changed = changed_parts(w.marks.presented.as_ref(), &shows);
                ahead = Some((shows, changed));
            }
            let marks_unchanged =
                matches!(&ahead, Some((_, Changed::Parts(parts))) if parts.is_empty());
            // Enforce any active immediate-present cooldown on BOTH the input path and the
            // frame path so a clean signal or early move can never bypass the 1-period gate.
            let cooldown_until = active_immediate_cooldown(w.immediate_cooldown_until, now);
            if cooldown_until.is_none() {
                w.immediate_cooldown_until = None;
            }
            // A window where no layer needs a frame needs no frames for now (input that
            // changes something marks it stale again); its frame signal is left for the
            // frame that changes something.
            let latch_held = w
                .latch
                .is_some_and(|l| !l.due && (latch_active || l.kind == super::LatchKind::Cooldown));
            if !picture_due && marks_key.is_none() && latch_held {
                w.stale = true;
                continue;
            }
            let mut poll_ready = |w: &mut Window, cooldown_armed: &mut bool| -> Go {
                let shown_yet = w.picture_shown || w.marks.presented.is_some();
                let taken = w.signal_taken;
                let held = latch_held || cooldown_until.is_some();
                if let Some(until) = cooldown_until
                    && w.latch.is_none()
                {
                    w.latch = Some(super::Latch {
                        at: until,
                        due: false,
                        kind: super::LatchKind::Cooldown,
                    });
                    *cooldown_armed = true;
                }
                let signals = w.marks.target.signals_taken();
                let go = if held {
                    Go::Wait
                } else {
                    let since = last_submit_at(w).map(|at| now.saturating_duration_since(at));
                    let on_game_output = window_on_game_output(origin, s.full_screen_game);
                    let input_due = taker == Taker::Input
                        && frame_driven
                        && (w.vblank.input_frame_due(since)
                            || unfocused_game_input_due(
                                s.activation,
                                on_game_output,
                                since,
                                w.vblank.nominal_period(),
                            ));
                    ready(&mut w.marks.target, shown_yet, taken, input_due)
                };
                if w.marks.target.signals_taken() != signals {
                    // Remember the taken credit immediately so it is never lost if `marks`
                    // ends up not presenting on this turn.
                    w.signal_taken = true;
                    let seen = Instant::now();
                    w.took = Some((taker, seen));
                    w.signal_seen = Some(seen);
                    if trace_on {
                        w.signal_qpc = Some(vblank_guard::qpc_now());
                        w.guard_look = None;
                    }
                }
                go
            };
            let mut go_opt: Option<Go> = None;
            if picture_due || marks_key.is_some() {
                let go = poll_ready(w, &mut cooldown_armed);
                // Not ready: the bands wait too, for the frame of the marks they go with,
                // unless those have nothing to repaint.
                if !go.presents() && !marks_unchanged {
                    if changes_highlight && w.deferred.is_none() {
                        let took = w.took;
                        w.deferred = Some(Deferral {
                            moved: move_at.unwrap_or(now),
                            took: took.map(|(t, _)| t),
                            by_clock,
                        });
                        let ago = |at: Option<Instant>| {
                            at.map(|at| now.saturating_duration_since(at).as_micros() as u64)
                        };
                        debug!(
                            window = index,
                            took_by = took.map_or("none", |(t, _)| t.name()),
                            took_ago_us = ago(took.map(|(_, at)| at)),
                            since_present_us = ago(w.presented_at),
                            "overlay highlight waits for the frame signal"
                        );
                    }
                    w.stale = true;
                    w.marks_waiting = true;
                    latch_cleared |= w.hover_check.take().is_some();
                    continue;
                }
                go_opt = Some(go);
            }
            // Update `SelectionLine` before painting `marks` and before `set_bands`:
            // - On normal frames (including while `w.veiled`, since `SelectionLine` holds no
            //   stale previous-capture swap-chain buffer), it updates right alongside
            //   `set_bands` before the single `w.stack.commit()` below.
            // - If `show_selection_line` fails, enter the `marks` fallback ONLY on a frame
            //   where `marks` can actually present (keeping the last complete visual state
            //   untouched until then). Once entered, the window stays in fallback until the
            //   overlay closes.
            let mut sel_changed = false;
            if !pictures_only && !freeze_exit {
                if w.selection_line.fallback_pending {
                    sel_changed = w.enter_selection_fallback();
                } else if !selection_on_marks {
                    let sel_look = LineLook {
                        scale,
                        dim,
                        dark: s.dark,
                    };
                    match w.put_selection_line(&self.renderer, want_selection_now, sel_look)? {
                        SelectionLineDone::Unchanged => {}
                        SelectionLineDone::Changed => sel_changed = true,
                        SelectionLineDone::Failed => {
                            let go = go_opt.unwrap_or_else(|| {
                                let go = poll_ready(w, &mut cooldown_armed);
                                go_opt = Some(go);
                                go
                            });
                            if !go.presents() {
                                w.selection_line.fallback_pending = true;
                                w.stale = true;
                                w.marks_waiting = true;
                                latch_cleared |= w.hover_check.take().is_some();
                                continue;
                            }
                            sel_changed = w.enter_selection_fallback();
                            selection_on_marks = true;
                            bands = None;
                            bands_due = w.stack.bands() != [None; 4];
                            painted_dim = true;
                            dim = if picking {
                                0.0
                            } else {
                                base_dim * risen * picker_factor
                            };
                            markup.selection_on_marks = true;
                            if let Some(l) = &mut markup.lens {
                                l.dim = dim;
                            }
                            marks_key = Some(key_for(&markup, dim));
                            ahead = None;
                        }
                    }
                }
            }
            // Whether painting the picture surface needs the window's single compositor commit.
            let mut picture_needs_commit = false;
            if picture_due || marks_key.is_some() {
                let go = go_opt.unwrap_or(Go::Wait);
                let Some(image) = &w.image else { continue };
                let size_label = if exiting || marks_key.is_none() {
                    None
                } else {
                    let cached = size_label.get_or_insert_with(|| format_size_label(selection));
                    if index + 1 == window_count {
                        cached.take()
                    } else {
                        cached.clone()
                    }
                };
                let painting = Instant::now();
                // First-presentation QPC / present-id profiling runs only when frame tracing
                // is enabled so ordinary desktop opens do zero extra QPC or DXGI queries.
                let paint_qpc = if trace_on
                    && index == s.bar_window
                    && s.pacing.is_some()
                    && w.fade.is_none()
                {
                    vblank_guard::qpc_now()
                } else {
                    0
                };
                // Every frame, whatever a held button drags, and with none held.
                if trace_on {
                    traced = Some(TraceRow {
                        paint_start_qpc: if paint_qpc != 0 {
                            paint_qpc
                        } else {
                            vblank_guard::qpc_now()
                        },
                        kind: s.press.map_or(TraceKind::Free, trace_kind),
                        highlight: changes_highlight,
                        ..TraceRow::default()
                    });
                }
                let mut dirty = 0;
                let mut painted = false;
                let mut whole = false;
                // When the marks layer's present was called, if it was, and when it returned.
                let mut marks_presented: Option<Instant> = None;
                let mut marks_immediate = false;
                let mut present_returned: Option<Instant> = None;
                if picture_due {
                    let part = paint_bottom(&mut w.picture, image, origin, w.picture_part.take())?;
                    // The picture surface lives on `w.stack`'s DirectComposition device: defer
                    // its submission to the single `w.stack.commit()` below so a replacement
                    // picture never commits a newer SelectionLine ahead of dim bands / underlay.
                    if w.picture.is_surface() {
                        picture_needs_commit = true;
                    } else {
                        let presenting = Instant::now();
                        #[cfg(test)]
                        if self.present_immediate {
                            w.picture.present_immediate()?;
                        } else {
                            w.picture.present()?;
                        }
                        #[cfg(not(test))]
                        w.picture.present()?;
                        self.presenting = self.presenting.saturating_add(presenting.elapsed());
                    }
                    w.picture_paints += 1;
                    w.picture_shown = true;
                    self.paints += 1;
                    painted = true;
                    whole = part.is_none();
                    let size = part.map_or_else(|| w.picture.size(), |r| r.size());
                    dirty += u64::from(size.w) * u64::from(size.h);
                }
                if let Some(key) = marks_key {
                    let view = OverlayView {
                        selection,
                        bar: &s.bar,
                        strip,
                        focus,
                        monitor: origin,
                        dim,
                        size_label,
                        dark: s.dark,
                        accent: s.accent,
                        motion: &motion,
                        backdrop: &w.backdrop,
                        transparency: s.transparency,
                        exiting,
                        markup,
                    };
                    let layer = &mut w.marks;
                    // Worked out above when the frame might have needed none.
                    let (shows, changed) = ahead.take().unwrap_or_else(|| {
                        let shows = footprint(&view);
                        let changed = if layer.target.can_present_parts() {
                            changed_parts(layer.presented.as_ref(), &shows)
                        } else {
                            Changed::Whole
                        };
                        (shows, changed)
                    });
                    if matches!(&changed, Changed::Parts(parts) if parts.is_empty()) {
                        // Nothing changed on this layer.
                        layer.shown_key = Some(key);
                    } else {
                        // A signal left from an earlier frame must not start the next one
                        // early.
                        layer.target.frame_ready();
                        let beginning = Instant::now();
                        let mut p = layer.target.begin()?;
                        if let Some(t) = &mut traced {
                            t.marks_begun_qpc = Some(vblank_guard::qpc_now());
                        }
                        let drawing = Instant::now();
                        p.translate(
                            -origin.left as f32,
                            -origin.top as f32,
                            |p| match &changed {
                                Changed::Whole => paint_marks(p, image, &view),
                                Changed::Parts(parts) => paint_marks_parts(p, image, &view, parts),
                            },
                        );
                        let finishing = Instant::now();
                        p.finish()?;
                        let marking = Instant::now();
                        // The frame that brings the marks waits for its drawing alone, not
                        // for what its present queues ([`Target::mark_drawn`]), unless the
                        // previous front buffer is already verified transparent.
                        if unveiling && !skip_unveil_wait && matches!(changed, Changed::Whole) {
                            layer.target.mark_drawn();
                        }
                        // The frame that brings the marks: where its paint went, for the log.
                        if unveiling {
                            let parts = &mut self.first_parts;
                            if let Some(from) = entered.take() {
                                parts.add(|p| &mut p.prepare_ms, beginning - from);
                            }
                            parts.add(|p| &mut p.begin_ms, drawing - beginning);
                            parts.add(|p| &mut p.draw_ms, finishing - drawing);
                            parts.add(|p| &mut p.finish_ms, marking - finishing);
                            parts.add(|p| &mut p.mark_ms, marking.elapsed());
                        }
                        if let Some(t) = &mut traced {
                            t.marks_painted_qpc = Some(vblank_guard::qpc_now());
                        }
                        // Unknown until the present below succeeds.
                        layer.presented = None;
                        layer.shown_key = None;
                        marks_presented = Some(Instant::now());
                        presented_marks = true;
                        w.marks_clean = false;
                        let on_game_output = window_on_game_output(origin, s.full_screen_game);
                        let immediate = use_immediate_present(
                            unveiling,
                            taker,
                            s.activation,
                            on_game_output,
                            w.presented_at.map(|at| now.saturating_duration_since(at)),
                            w.vblank.nominal_period(),
                        );
                        #[cfg(test)]
                        let immediate = immediate || self.present_immediate;
                        marks_immediate = immediate && !unveiling;
                        match &changed {
                            Changed::Whole => {
                                if immediate {
                                    layer.target.present_immediate()?;
                                } else {
                                    layer.target.present()?;
                                }
                            }
                            Changed::Parts(parts) => {
                                if origin.left == 0 && origin.top == 0 {
                                    if immediate {
                                        layer.target.present_parts_immediate(parts)?;
                                    } else {
                                        layer.target.present_parts(parts)?;
                                    }
                                } else if parts.len() <= 16 {
                                    let mut local = [Rect::default(); 16];
                                    for (dst, src) in local.iter_mut().zip(parts.iter()) {
                                        *dst = src.translate(-origin.left, -origin.top);
                                    }
                                    if immediate {
                                        layer
                                            .target
                                            .present_parts_immediate(&local[..parts.len()])?;
                                    } else {
                                        layer.target.present_parts(&local[..parts.len()])?;
                                    }
                                } else {
                                    let local: Vec<Rect> = parts
                                        .iter()
                                        .map(|r| r.translate(-origin.left, -origin.top))
                                        .collect();
                                    if immediate {
                                        layer.target.present_parts_immediate(&local)?;
                                    } else {
                                        layer.target.present_parts(&local)?;
                                    }
                                }
                            }
                        }
                        let returned = Instant::now();
                        if unveiling {
                            unveil_returned = Some(returned);
                        }
                        if let Some(t) = &mut traced {
                            t.present_done_qpc = Some(vblank_guard::qpc_now());
                            t.sync_interval = Some(u8::from(!immediate));
                        }
                        present_returned = Some(returned);
                        self.presenting =
                            self.presenting
                                .saturating_add(returned.saturating_duration_since(
                                    marks_presented.unwrap_or(returned),
                                ));
                        layer.presented = Some(shows);
                        layer.shown_key = Some(key);
                        self.paints += 1;
                        painted = true;
                        whole |= matches!(changed, Changed::Whole);
                        let marks_px = match &changed {
                            Changed::Whole => {
                                let size = layer.target.size();
                                u64::from(size.w) * u64::from(size.h)
                            }
                            Changed::Parts(parts) => parts
                                .iter()
                                .map(|r| u64::from(r.width()) * u64::from(r.height()))
                                .sum(),
                        };
                        dirty += marks_px;
                        self.marks_px = marks_px;
                    }
                }
                // `ready` may have taken the frame signal: when `marks` did not present,
                // keep the taken credit so the next move never waits for a signal that cannot
                // arrive (not when it was not there: a frame with unchanged marks that did not
                // wait for it).
                w.signal_taken = if presented_marks {
                    false
                } else {
                    w.signal_taken || (!painted && go.presents())
                };
                if !painted {
                    traced = None;
                }
                if let Some(at) = marks_presented {
                    w.took = None;
                    w.presented_at = Some(at);
                    w.immediate_cooldown_until = if marks_immediate {
                        w.vblank.nominal_period().map(|period| at + period)
                    } else {
                        None
                    };
                }
                // A highlight change whose marks had nothing to repaint (the bars' acrylic
                // holds the light where it was while it flies) still shows now: the line and
                // the light commit below. It ends a deferral and a late latch as a frame does.
                let shown_by_commit =
                    !painted && marks_unchanged && changes_highlight && go.presents();
                if painted || shown_by_commit {
                    let deferred = w.deferred.take();
                    let prev_latch = w.latch.take();
                    latch_cleared |= prev_latch.is_some();
                    if s.drag.is_some() {
                        let paint = painting.elapsed();
                        let presented = marks_presented.unwrap_or(painting);
                        let times = FrameTimes {
                            signal: w.signal_seen,
                            messages: turn.map_or(0, |t| t.messages),
                            handling: turn.map_or(Duration::ZERO, |t| t.handling),
                            paint: presented.saturating_duration_since(painting),
                            present: present_returned
                                .map_or(Duration::ZERO, |r| r.saturating_duration_since(presented)),
                            commit: Duration::ZERO,
                        };
                        // Recorded once the bands are committed, with the commit's time.
                        drag_frame = Some((paint, dirty, times));
                        // A move's frame presented without its signal: only on a display in
                        // variable refresh ([`Self::redraw`]).
                        if taker == Taker::Input
                            && frame_driven
                            && matches!(go, Go::Ready | Go::Shown)
                            && let Some(drag) = &mut s.drag
                        {
                            drag.paced_by_input();
                        }
                    }
                    highlight_painted = true;
                    if let (Some(h), Some(shown)) = (highlight_now, s.highlight_shown)
                        && h != shown
                    {
                        highlight_recorded = true;
                        s.highlight.record(now, painting.elapsed(), dirty);
                        s.highlight_whole += u32::from(whole);
                        let at = marks_presented.unwrap_or(now);
                        let (how, from) = match deferred {
                            Some(d) => (deferred_name(d.took), d.moved),
                            None => (go.name(), move_at.unwrap_or(now)),
                        };
                        let delay = at.saturating_duration_since(from);
                        let by_clock = deferred.map_or(by_clock, |d| d.by_clock);
                        s.highlight_timing
                            .record(how, deferred.is_none(), by_clock, delay);
                        debug!(
                            window = index,
                            how,
                            by_clock,
                            delay_us = delay.as_micros() as u64,
                            "overlay highlight change"
                        );
                    }
                    // Frames painted while the compositor fades (input, or the bars' own
                    // animations), and the one that starts the fade.
                    if painted && index == s.bar_window && s.pacing.is_some() {
                        let presented = marks_presented.unwrap_or(painting);
                        fade_frame = Some((
                            w.fade.is_some(),
                            FrameTimes {
                                signal: w.signal_seen,
                                messages: turn.map_or(0, |t| t.messages),
                                handling: turn.map_or(Duration::ZERO, |t| t.handling),
                                paint: presented.saturating_duration_since(painting),
                                present: present_returned.map_or(Duration::ZERO, |r| {
                                    r.saturating_duration_since(presented)
                                }),
                                commit: Duration::ZERO,
                            },
                            paint_qpc,
                        ));
                    }
                }
            }
            // Coalesce any pending compositor property changes now that this window is
            // actually committing (deferred frames above left `commit_pending` untouched).
            let mut commit =
                std::mem::take(&mut w.commit_pending) || sel_changed || picture_needs_commit;
            // The zone line goes where it is at this frame, in the commit of the light it lies
            // on (and of the marks just presented, or already shown). At the exit it keeps
            // what it shows until the fade.
            let want = if exiting { w.line.shown() } else { zone };
            let look = LineLook {
                scale,
                dim,
                dark: s.dark,
            };
            let done = w.put_line(&self.renderer, want, look)?;
            if done.changed {
                commit = true;
                // The line changed on screen, though the marks may not.
                highlight_painted = true;
            }
            let mut hint_shown = false;
            if !exiting {
                let hint_done = w.put_hint(
                    &self.renderer,
                    &super::hint::HintPass {
                        want: hint_want,
                        glide_target: hint_glide,
                        leaving: hint_leaving,
                        selection,
                        marks_motion: &motion.marks,
                        extractor: is_extractor,
                        dark: s.dark,
                        accent: s.accent,
                        scale_percent: scale,
                        dim,
                        transparency: s.transparency,
                        now,
                    },
                )?;
                if hint_done.changed {
                    commit = true;
                }
                hint_shown = hint_done.shown;
            }
            // The dim moves with the marks' frame just presented: committed right after it.
            if bands_due {
                w.stack.set_bands(bands.as_ref())?;
                commit = true;
            }
            // A highlight crossing whose marks frame key stayed identical (e.g. `bars_light`
            // held acrylic steady while the zone line started flying) bypassed the marks
            // swap chain completely: clear any armed latch/deferral and record its timing.
            if !highlight_recorded && changes_highlight && (done.changed || bands_due) {
                let deferred = w.deferred.take();
                let prev_latch = w.latch.take();
                latch_cleared |= prev_latch.is_some();
                highlight_painted = true;
                s.highlight.record(now, Duration::ZERO, 0);
                let (how, from) = match deferred {
                    Some(d) => (deferred_name(d.took), d.moved),
                    None => ("compositor", move_at.unwrap_or(now)),
                };
                let delay = now.saturating_duration_since(from);
                let by_clock = deferred.map_or(by_clock, |d| d.by_clock);
                s.highlight_timing
                    .record(how, deferred.is_none(), by_clock, delay);
            }
            // The light coming in or going: the compositor fades its cover in the same
            // commit as the bands it lies in, with no frame of ours meanwhile. At the exit
            // it stays as it is and fades out with the dim.
            if !exiting {
                let cover = motion
                    .marks
                    .light_fade
                    .filter(|_| !picking && bands.is_some())
                    .and_then(|f| {
                        let r = f.rect.intersect(&origin)?;
                        Some((r.translate(-origin.left, -origin.top), f))
                    });
                if w.stack
                    .show_light_cover(cover.as_ref().map(|(r, f)| (*r, f)))?
                {
                    commit = true;
                }
            }
            // The marks come with their first frame presented on the shown window
            // ([`Window::veiled`]), in the same commit. That commit waits for the graphics
            // card to finish the frame's drawing ([`frame_drawn`]): a commit that reached
            // the compositor before the frame did would show the layer's old frame for one
            // compositor frame. When the wait runs out the marks stay at 0, and the window
            // waits again on its next turns, up to [`UNVEIL_TRIES`] in all. Counted with
            // the presents, and on its own ([`State::unveil_wait`]).
            if unveiling && (presented_marks || w.unveil_tries > 0 || w.marks.presented.is_some()) {
                let (done, late, gave_up) = if skip_unveil_wait {
                    (true, false, false)
                } else {
                    let waiting = Instant::now();
                    let done = frame_drawn_now(&mut w.marks.target);
                    let waited = waiting.elapsed();
                    unveil_waited = waited;
                    self.presenting = self.presenting.saturating_add(waited);
                    self.unveil_wait = self.unveil_wait.saturating_add(waited);
                    w.unveil_waited = w.unveil_waited.saturating_add(waited);
                    let late = w.unveil_tries > 0;
                    if !done {
                        w.unveil_tries += 1;
                    }
                    let gave_up = w.unveil_tries >= UNVEIL_TRIES;
                    (done, late, gave_up)
                };
                if done || gave_up {
                    if late || gave_up {
                        info!(
                            window = index,
                            waits = w.unveil_tries + u32::from(done),
                            wait_ms = snip_capture::ms(w.unveil_waited),
                            gave_up,
                            "overlay: the marks came late"
                        );
                    }
                    w.stack.set_marks(1.0)?;
                    w.veiled = false;
                    w.unveil_tries = 0;
                    w.unveil_waited = Duration::ZERO;
                    commit = true;
                }
            }
            // Quick markup drawings and Scan text highlights sit on `Layers::underlay`
            // (directly above the frozen picture and below `dim_group` and `SelectionLine`).
            // Updated in the same commit as `dim_bands` and `SelectionLine` so resizing a
            // selection across a drawing clips atomically in hardware with zero repaints.
            let mut underlay_painted = false;
            let underlay_period = w
                .vblank
                .nominal_period()
                .unwrap_or(Duration::from_millis(16));
            let underlay_waiting = frame_driven
                && !picture_due
                && !presented_marks
                && !unveiling
                && w.underlay_paced_at
                    .is_some_and(|at| now.saturating_duration_since(at) < underlay_period);
            if !pictures_only && !underlay_waiting && (!exiting || held || record_handoff) {
                let mut underlay_markup = markup_now();
                if let Some(d) = &mut underlay_markup.drawing {
                    d.dirty = (!w.drawing_dirty.is_empty()).then_some(w.drawing_dirty.as_slice());
                }
                let underlay_view = OverlayView {
                    selection,
                    bar: &s.bar,
                    strip,
                    focus,
                    monitor: origin,
                    dim,
                    size_label: None,
                    dark: s.dark,
                    accent: s.accent,
                    motion: &motion,
                    backdrop: &w.backdrop,
                    transparency: s.transparency,
                    exiting,
                    markup: underlay_markup,
                };
                let underlay_done = if let Some(img) = w.image.as_ref() {
                    w.underlay
                        .update(&self.renderer, &w.stack, img, &underlay_view)?
                } else {
                    snip_render::UnderlayUpdate::default()
                };
                w.drawing_dirty.clear();
                if underlay_done.changed {
                    commit = true;
                }
                if underlay_done.painted_px > 0 {
                    underlay_painted = true;
                    if !presented_marks {
                        self.paints += 1;
                        self.marks_px = underlay_done.painted_px;
                    } else {
                        self.marks_px = self.marks_px.saturating_add(underlay_done.painted_px);
                    }
                }
            }
            if presented_marks || !frame_driven {
                w.underlay_paced_at = None;
            } else if underlay_painted {
                w.underlay_paced_at = Some(now);
            }
            // Still at `now` means this frame is the final one; a painted dim that rises
            // (or returns from the colour picker) needs the next frame too, and so do marks
            // still held back for their frame. In `selection_on_marks` fallback, `marks` also
            // paints incoming/outgoing `light_fade` covers and hover flights, so keep pacing
            // on `marks` until those finish.
            let fallback_light_fade =
                selection_on_marks && !exiting && !picking && motion.marks.light_fade.is_some();
            w.stale = moving
                || underlay_waiting
                || fallback_light_fade
                || (painted_dim && (rising || picker_running))
                || (w.veiled && w.unveil_tries > 0);
            w.marks_waiting = marks_animating
                || (selection_on_marks && (moving || fallback_light_fade))
                || !w.picture_shown
                || w.marks.presented.is_none()
                || (painted_dim && (rising || picker_running))
                || (w.veiled && w.unveil_tries > 0);
            if w.marks_waiting {
                latch_cleared |= w.hover_check.take().is_some();
            }
            // Both layers show what the fade needs: the compositor takes it from here.
            if let Some(curve) = &curve
                && w.fade.is_none()
                && w.picture_shown
                && w.marks.presented.is_some()
            {
                if exiting {
                    if exit.is_some_and(|from| from <= 0.0) {
                        w.stack.set_dim(0.0)?;
                    } else {
                        w.stack.fade_dim(curve)?;
                    }
                    // The marks, and the zone line, leave as marks that go fade where they
                    // are: on the dim's long faint tail a thin bright line
                    // stayed in sight over a screen that already looked undimmed. A dim
                    // painted into the marks fades as the dim. At the entrance they are
                    // there already.
                    let exit_marks_curve = if painted_dim {
                        curve.clone()
                    } else {
                        marks_leave()
                    };
                    w.stack.fade_marks(&exit_marks_curve)?;
                    w.line_exit()?;
                    w.selection_line_exit(&exit_marks_curve)?;
                    w.underlay_exit(&exit_marks_curve)?;
                    w.hint_exit(&exit_marks_curve)?;
                } else {
                    // The entrance: begun a frame back, so the dim's first visible step
                    // comes with the capture bar's first frame.
                    let fading = Instant::now();
                    w.stack.fade_dim_begun(curve, ENTRANCE_HEAD_START_FRAMES)?;
                    if unveil_returned.is_some() {
                        self.first_parts.add(|p| &mut p.fade_ms, fading.elapsed());
                    }
                }
                commit = true;
                let started = Instant::now();
                w.fade = Some(started);
                fades_started = Some(started);
            }
            let mut commit_took = Duration::ZERO;
            if let Some(returned) = unveil_returned {
                let layers = returned.elapsed().saturating_sub(unveil_waited);
                self.first_parts.add(|p| &mut p.layers_ms, layers);
            }
            if commit {
                // A frame of the compositor's layers alone (no layer was due): traced too, so
                // a crossing the line and bands show is in the trace ([`frame_trace`]).
                if trace_on && traced.is_none() {
                    traced = Some(TraceRow {
                        paint_start_qpc: vblank_guard::qpc_now(),
                        kind: s.press.map_or(TraceKind::Free, trace_kind),
                        highlight: changes_highlight,
                        layers_only: true,
                        ..TraceRow::default()
                    });
                }
                let committing = Instant::now();
                w.stack.commit()?;
                commit_took = committing.elapsed();
                if hint_shown && let Some(since) = s.feedback_at.take() {
                    info!(
                        window = index,
                        by = taker.name(),
                        ms = since.elapsed().as_secs_f64() * 1000.0,
                        "overlay: a held-back press's hint presented"
                    );
                }
                if unveiling {
                    self.first_parts.add(|p| &mut p.commit_ms, commit_took);
                    tail_from = Some(Instant::now());
                }
                if let Some((_, _, times)) = &mut drag_frame {
                    times.commit = commit_took;
                }
                if let Some(t) = &mut traced {
                    t.commit_done_qpc = Some(vblank_guard::qpc_now());
                }
            }
            // Nothing to show on this window at this pass of a drag, its signal already taken:
            // the next moves leave it to the compositor clock's next frame
            // ([`window_waits_frame_driven`]).
            w.idle_paced_at = (frame_driven
                && w.signal_taken
                && !presented_marks
                && !commit
                && !underlay_painted)
                .then_some(now);
            // A frame of the fade, with its swap chain's statistics, or the one that started
            // it (not sampled: it is the show's first frame, whose time counts); what the
            // thread did before it goes with it.
            let mut fade_sample = None;
            if let Some((counted, mut times, first_paint_qpc)) = fade_frame
                && (counted || w.fade.is_some())
                && let Some(pacing) = &mut s.pacing
            {
                times.commit = commit_took;
                let busy = now.elapsed();
                if counted {
                    let sample = w.marks.target.swap_sample();
                    fade_sample = Some(sample);
                    pacing.record(now, times, busy, activity, sample, changes_highlight);
                } else {
                    let (commit_qpc, present_id) = if trace_on {
                        (vblank_guard::qpc_now(), w.marks.target.last_present_count())
                    } else {
                        (0, None)
                    };
                    pacing.started(
                        now,
                        times,
                        busy,
                        None,
                        first_paint_qpc,
                        commit_qpc,
                        present_id,
                    );
                }
                crate::turn_watch::reset();
            }
            // A drag of the selection's frame, and any frame traced.
            let drag = drag_frame.zip(s.drag.as_mut());
            // During any drag the vblank guard acts on (a selection's or a markup stroke's:
            // [`State::frame_driven`]), its clock learns from each frame presented.
            let guard_learns = frame_driven && presented_marks;
            if drag.is_none() && traced.is_none() && !guard_learns {
                continue;
            }
            let drag = drag.map(|((paint, dirty, times), drag)| {
                drag.record_timed(now, paint, dirty, times);
                drag
            });
            // After the present and the commit, off the frame's way to the screen.
            let sample = fade_sample.unwrap_or_else(|| w.marks.target.swap_sample());
            if let (Some(trace), Some(mut row)) = (&mut s.trace, traced) {
                let freq = vblank_guard::qpc_freq();
                row.window = index;
                row.frame = trace.next_frame(index);
                // A frame of the layers alone went out on no frame signal and presented
                // nothing: those columns stay empty, and the signal's guard look waits for
                // the frame that presents.
                if !row.layers_only {
                    row.signal_qpc = w.signal_qpc;
                    // The clock as it was at the signal: during a drag of the selection it
                    // learns this frame's sample below.
                    row.guard_next_vblank_qpc =
                        w.signal_qpc.and_then(|q| w.vblank.next_refresh(q, freq));
                    row.guard = w.guard_look.take();
                    row.present_id = w.marks.target.last_present_count();
                }
                row.sample = sample;
                // One more call per frame: only when asked for ([`frame_trace`]).
                row.comp_next_frame_qpc = frame_trace::compositor_on()
                    .then(|| w.stack.compositor_next_frame_qpc(freq))
                    .flatten();
                row.idle_qpc = (!w.stale && !exiting && motion.marks.light.is_none()).then(|| {
                    let done_qpc = row
                        .commit_done_qpc
                        .into_iter()
                        .chain(row.present_done_qpc)
                        .max()
                        .unwrap_or(row.paint_start_qpc);
                    let rem = compositor_remaining(
                        now,
                        rising,
                        fades_started,
                        fade_length,
                        self.fade_end,
                        s.picker_dim.filter(|_| picker_running),
                        (!picking).then_some(motion.marks.light_fade).flatten(),
                        want,
                        scale,
                        w.hint.opacity_remaining(now),
                    );
                    let ticks = (rem.as_secs_f64() * freq as f64).ceil() as i64;
                    done_qpc.saturating_add(ticks)
                });
                if let Some(r) = highlight_now.flatten() {
                    row.highlight_left = Some(r.left);
                    row.highlight_right = Some(r.right);
                }
                trace.push(row);
            }
            if guard_learns || drag.is_some() {
                // The monitor's own rate, once, shared via `Window::refresh_hz`.
                if !self.test_mode {
                    w.ensure_vblank_rate(vblank_guard::qpc_freq(), monitor_hz);
                }
                w.vblank.observe(sample);
            }
            if let Some(drag) = drag {
                drag.record_swap(index, sample);
                if trace_on || drag.should_sample_mode() {
                    drag.record_mode(w.marks.target.presentation_mode());
                }
            }
        }
        if highlight_painted {
            s.zone_log.flight_sample(now, motion.marks.light.is_some());
            if let Some(at) = marks_sample_at {
                s.last_marks_at = Some((at, frame_turns));
            }
            if let Some(h) = highlight_now {
                if h.is_some() {
                    s.zone_log.submitted.get_or_insert_with(Instant::now);
                }
                s.highlight_shown = Some(h);
            }
        }
        // The key-opened picker asks for the whole desktop's pixels once Frame 1 is out
        // (normally started in `prepare_bars` off Frame 1's critical path; Frame 2+ fallback
        // here covers deferred clean pictures or skipped bar warm-up).
        if !exiting
            && !any_unveiled
            && self.windows.iter().any(|w| w.marks.presented.is_some())
            && let (SessionMode::Picker { picker, .. }, Some(frozen)) =
                (&mut s.mode, s.frozen.as_ref())
            && picker.presented(frozen, &self.layout)
        {
            for w in &mut self.windows {
                w.stale = true;
            }
        }
        if let Some(started) = fades_started {
            if first_fade
                && !exiting
                && let Stage::Entering { since } = &mut s.stage
            {
                *since = started;
            }
            self.extend_fade(started + fade_length);
        }
        if !self.hover_latches() {
            for w in &mut self.windows {
                latch_cleared |= w.hover_check.take().is_some();
            }
        }
        if latch_cleared || cooldown_armed {
            self.arm_latch_timer();
        }
        if let Some(from) = tail_from {
            self.first_parts.add(|p| &mut p.tail_ms, from.elapsed());
        }
        Ok(())
    }

    /// Paints the change now on each monitor whose display can take a frame, so a pointer
    /// move shows at once, whatever else animates; the other monitors show it at their next
    /// frame signal, with the latest state then ([`present_decision`]). Animations and input
    /// share the frames: never more than one per refresh, never one queued behind another.
    /// A failure (such as a graphics reset) closes the overlay as cancelled.
    ///
    /// During a drag of the selection ([`State::frame_driven`]) a window that has shown a
    /// frame is only marked for its next one, and its frame signal is left for the loop's
    /// wait ([`present_decision`]); only a window whose signal was already taken with no frame
    /// since (after a pause) presents now. Not on a display in variable refresh
    /// ([`vblank_guard::VblankClock::input_frame_due`]): there the move presents as other
    /// input does, so the display, which refreshes when the frame comes, follows the mouse.
    pub(super) fn redraw(&mut self) {
        self.redraw_from(Taker::Input);
    }

    /// Timer-driven redraw (tooltips, lens/zones timers, fade settle, late zone panels):
    /// behaves like [`State::redraw`] except it is tagged [`Taker::Timer`] so non-input timers
    /// never trigger unfocused game `SyncInterval = 0` presents or bypass drag pacing.
    pub(super) fn redraw_timer(&mut self) {
        self.redraw_from(Taker::Timer);
    }

    pub(super) fn redraw_from(&mut self, taker: Taker) {
        self.refresh_chips();
        if !self.cursor_fresh.replace(false) {
            self.refresh_cursor();
        }
        let frame_driven = self.frame_driven();
        for w in &mut self.windows {
            w.stale = true;
        }
        // Per-output pacing during frame-driven drags (`frame_driven`): on 1-8 kHz mice,
        // `WM_MOUSEMOVE` calls arrive while an output is still waiting for its next frame
        // signal, compositor clock refresh (for underlay ink), or post-immediate cooldown.
        // Decide waiting per output so an idle second monitor never defeats coalescing on the
        // active drawing monitor, and skip `Motion` / `dim_bands` / `frame_key()` work
        // altogether when every output waits.
        const STACK_SKIP: usize = 16;
        let mut skip_stack = [windows::Win32::Foundation::HWND::default(); STACK_SKIP];
        let mut skip_len = 0usize;
        let mut skip_extra = Vec::new();
        if frame_driven && !self.windows.is_empty() {
            let now = Instant::now();
            let game_ctx = self
                .session
                .as_ref()
                .map(|s| (s.activation, s.full_screen_game));
            let pointer = self.session.as_ref().and_then(|s| s.last_pointer);
            let mut all_wait = true;
            let mut armed_cooldown = false;
            for w in &mut self.windows {
                if window_waits_frame_driven(w, now, taker, game_ctx, pointer) {
                    if skip_len < STACK_SKIP {
                        skip_stack[skip_len] = w.hwnd;
                        skip_len += 1;
                    } else {
                        skip_extra.push(w.hwnd);
                    }
                    if !w.signal_taken {
                        w.marks_waiting = true;
                    }
                    if let Some(until) = active_immediate_cooldown(w.immediate_cooldown_until, now)
                        && w.latch.is_none()
                    {
                        w.latch = Some(super::Latch {
                            at: until,
                            due: false,
                            kind: super::LatchKind::Cooldown,
                        });
                        armed_cooldown = true;
                    }
                } else {
                    all_wait = false;
                }
            }
            if armed_cooldown {
                self.arm_latch_timer();
            }
            if all_wait {
                if let Some(s) = self.session.as_mut() {
                    s.motion.set_bar_away(bar_away(s), now);
                }
                return;
            }
        }
        let painted = self.paint_windows(
            taker,
            |w| {
                !skip_stack[..skip_len].contains(&w.hwnd)
                    && (skip_extra.is_empty() || !skip_extra.contains(&w.hwnd))
            },
            |t, shown, taken, input_due| {
                let paced = t.frame_waitable().is_some();
                let waits_for_signal = frame_driven && !input_due;
                present_decision(
                    shown,
                    paced,
                    waits_for_signal,
                    taken,
                    t,
                    Target::frame_ready,
                    |t| t.last_frame_shown().is_some_and(|(shown, ..)| shown),
                )
            },
        );
        if painted.is_err() {
            self.cancel_by(Cancel::Broken("a picture failed to paint"));
        }
    }
}

/// When a frame painted at `now` sets the selection's marks off after a change
/// (`.0`) and the moment it samples them at (`.1`), from the moment the last frame that
/// moved them sampled (`last.0`, and `last.1` whether it was painted in this same frame
/// turn) and one refresh (`lead`).
///
/// A frame samples one refresh ahead, `now + lead`, so the first frame after the highlight
/// moves to another window already shows it on its way; and never before the last one. A
/// frame painted for input in the same turn as the last one, before the moment that one
/// sampled (the pointer crossing into another window between two of the compositor's
/// frames), goes to the same compositor frame and takes that one's place there: it
/// samples the same moment, and the compositor's next frame samples a refresh further on.
/// Its change sets off a refresh before that moment, from where the frame on screen shows
/// the marks, so it already moves a refresh's way, as the first frame of any change does.
/// Sampling it a refresh past the last one instead (as up to 2026-12-12) left the next
/// compositor frame the same moment to sample: the line and the light stood still for a
/// refresh at almost every crossing (`cargo xtask smooth`, zones hover and window sweep).
pub(super) fn marks_times(
    now: Instant,
    last: Option<(Instant, bool)>,
    lead: Duration,
) -> (Instant, Instant) {
    match last {
        Some((last, true)) if now < last => (last.checked_sub(lead).unwrap_or(now), last),
        Some((last, _)) => (last.max(now), last.max(now + lead)),
        None => (now, now + lead),
    }
}

/// Whether a window repainted for input presents now: when it has shown no frame since it
/// appeared (`shown` false), is not paced, its frame signal was taken with no frame since
/// (`taken`: the display can take one, and the signal will not come again until a frame is
/// presented), or its display has taken its last frame (`ready`, asked only when needed, as
/// asking takes the signal). Otherwise it presents at its next frame signal, with the
/// latest state then: a frame queued behind one the display has not taken yet would show
/// an older pointer position for a refresh longer, and presenting to a swap chain that
/// cannot take a frame blocks the thread.
///
/// While the pointer drives the picture (`frame_driven`: a drag of the selection), input
/// never asks `ready`, so it never takes the signal: the frame is painted when the loop's
/// wait returns the signal ([`Overlay::on_frame`]), early in the refresh, with the pointer
/// where it is then. Frames presented as moves came landed anywhere in the refresh, and
/// some showed a refresh late (`cargo xtask smooth`, 2026-11-22: 5 to 15 % of a drag's
/// frames); and a move that took the signal only to leave the frame for later made that
/// refresh go without one (a mouse polled at 4 to 8 kHz wakes the loop all the time:
/// 125 to 140 frames/s at 240 Hz, 2026-11-22). Only after a pause, the signal taken by a
/// frame that had nothing to paint, does a move present at once.
///
/// Other input (a new highlight in Window mode, a button's look) whose signal is not there
/// asks `displayed` last (the swap chain's statistics, [`Target::last_frame_shown`]): when
/// the display has shown the last frame presented, a frame presented now is queued behind
/// none, so it presents at once although the signal is missing. The answer says why
/// ([`Go`]), for the log.
pub(super) fn present_decision<T: ?Sized>(
    shown: bool,
    paced: bool,
    frame_driven: bool,
    taken: bool,
    target: &mut T,
    ready: impl FnOnce(&mut T) -> bool,
    displayed: impl FnOnce(&T) -> bool,
) -> Go {
    if !shown {
        Go::First
    } else if !paced {
        Go::Unpaced
    } else if taken {
        Go::Taken
    } else if frame_driven {
        Go::Wait
    } else if ready(target) {
        Go::Ready
    } else if displayed(target) {
        Go::Shown
    } else {
        Go::Wait
    }
}

/// Longest remaining duration of any compositor-run animation active at `now` (entrance
/// dim fade, picker dim fade, light-cover fade, zone-line opacity or entrance scale-in, or
/// hint opacity fade). Called only when the opt-in frame trace is enabled.
#[allow(
    clippy::too_many_arguments,
    reason = "pure trace helper over current frame state"
)]
fn compositor_remaining(
    now: Instant,
    rising: bool,
    fades_started: Option<Instant>,
    fade_length: Duration,
    fade_end: Option<Instant>,
    picker_dim: Option<super::PickerDim>,
    light_fade: Option<snip_render::LightFade>,
    zone: Option<snip_render::ZoneLineView>,
    scale: u32,
    hint_rem: Duration,
) -> Duration {
    let mut rem = hint_rem;
    if let Some(started) = fades_started {
        rem = rem.max((started + fade_length).saturating_duration_since(now));
    }
    if let Some(end) = fade_end {
        rem = rem.max(end.saturating_duration_since(now));
    } else if rising {
        rem = rem.max(fade_length);
    }
    if let Some(d) = picker_dim {
        rem = rem.max((d.since + PICKER_DIM_TIME).saturating_duration_since(now));
    }
    if let Some(f) = light_fade {
        rem = rem.max((f.since + f.length()).saturating_duration_since(now));
    }
    if let Some(z) = zone {
        if !z.opacity.done(now) {
            let dur = Duration::from_secs_f64(z.opacity.curve().duration.max(0.0));
            rem = rem.max((z.opacity.since + dur).saturating_duration_since(now));
        }
        if let Some(since) = z.entrance {
            let dur = Duration::from_secs_f64(
                snip_render::appear_curves(z.target, snip_render::appear_out_px(scale))
                    .0
                    .duration
                    .max(0.0),
            );
            rem = rem.max((since + dur).saturating_duration_since(now));
        }
    }
    rem
}

/// The hidden picture pass never draws marks. A normal exit can reuse marks
/// already presented, even when the selection has since changed. Neither
/// needs to hash the controls and motion for a frame it cannot show.
fn next_marks_key(
    pictures_only: bool,
    freeze_exit: bool,
    presented: bool,
    fallback_pending: bool,
    shown_key: Option<u64>,
    compute: impl FnOnce() -> u64,
) -> Option<u64> {
    if pictures_only || (freeze_exit && presented) {
        return None;
    }
    let key = compute();
    (!presented || fallback_pending || shown_key != Some(key)).then_some(key)
}

/// A hash of everything that decides what a window of the overlay paints, besides what
/// stays the same while it is open (its monitor, the frozen picture, the theme): equal
/// keys, the same pixels. The selection counts by its revision, so this costs no copy of
/// a freeform shape however long.
///
/// Made in two steps, as all windows of one pass share nearly everything (the bars, the
/// menus, the motion): [`frame_key_shared`] once per pass, then [`frame_key_finish`] per
/// window with what differs between them, the dim and the lens (whose dim is the
/// window's). The drawing counts by its revision only, never by a window's dirty parts.
#[cfg(test)]
#[allow(clippy::too_many_arguments, reason = "everything one frame shows")]
fn frame_key(
    selection: &Selection,
    bar: &Bar,
    strip: Option<&Bar>,
    markup: &MarkupView<'_>,
    focus: Option<ControlId>,
    dim: f32,
    motion: &Motion,
    exiting: bool,
    picking: bool,
) -> u64 {
    let shared = frame_key_shared(
        selection, bar, strip, markup, focus, motion, exiting, picking,
    );
    frame_key_finish(
        &shared,
        markup.lens.as_ref(),
        dim,
        markup.selection_on_marks,
        &motion.marks,
    )
}

/// A window's frame key ([`frame_key`]) from the pass's `shared` part, with its `lens`,
/// `dim`, and whether the selection frame fell back onto `marks`.
fn frame_key_finish(
    shared: &DefaultHasher,
    lens: Option<&LensView>,
    dim: f32,
    selection_on_marks: bool,
    marks_motion: &snip_render::SelectionMotion,
) -> u64 {
    let mut h = shared.clone();
    if let Some(l) = lens {
        l.hash_into(&mut h);
    }
    dim.to_bits().hash(&mut h);
    selection_on_marks.hash(&mut h);
    if selection_on_marks {
        marks_motion.light.hash(&mut h);
        marks_motion
            .light_fade
            .map(|f| (f.rect, f.opacity.to_bits()))
            .hash(&mut h);
    }
    h.finish()
}

/// The part of [`frame_key`] every window of a pass shares: all but the lens and the dim,
/// which `markup`'s lens and the window's dim give per window ([`frame_key_finish`]).
#[allow(clippy::too_many_arguments, reason = "everything one frame shows")]
fn frame_key_shared(
    selection: &Selection,
    bar: &Bar,
    strip: Option<&Bar>,
    markup: &MarkupView<'_>,
    focus: Option<ControlId>,
    motion: &Motion,
    exiting: bool,
    picking: bool,
) -> DefaultHasher {
    let mut h = DefaultHasher::new();
    picking.hash(&mut h);
    if let Some(m) = &markup.magnifier {
        m.hash_into(&mut h);
    }
    markup.label_fade.map(f32::to_bits).hash(&mut h);
    // In pure hover / empty state, `paint_marks` reads only `Shape::lit_marks` (which holds
    // `bars_light` steady while the zone line flies). Hashing that effective marks hole instead
    // of `selection.revision()` keeps `marks_key` empty on frame 1 of every hover crossing
    // and wheel step, skipping `footprint()`, `changed_parts()`, and `ready()`.
    if selection.region().is_none()
        && selection.dragging_rect().is_none()
        && selection.drawing_points().is_none()
    {
        0u8.hash(&mut h);
        let marks_hole = selection.hover_rect().map(|r| {
            if markup.extractor.is_some() {
                r
            } else {
                motion.marks.bars_light.or(motion.marks.light).unwrap_or(r)
            }
        });
        marks_hole.hash(&mut h);
    } else {
        1u8.hash(&mut h);
        selection.revision().hash(&mut h);
    }
    bar.hash(&mut h);
    strip.hash(&mut h);
    // Quick markup drawings and Scan text word highlights live on `Layers::underlay` except
    // for Text extractor's settled `lines` view, so they never dirty `marks`'s frame key.
    let marks_owns_markup = markup.extractor.as_ref().is_some_and(|e| e.lines.is_some());
    if marks_owns_markup {
        markup.drawing.map(|d| d.revision).hash(&mut h);
        markup.text.map(|t| t.revision).hash(&mut h);
    }
    markup.chips.hash(&mut h);
    markup.flyout.hash(&mut h);
    markup.pinned_format.hash(&mut h);
    markup.tooltip.hash(&mut h);
    markup.key_tips.hash(&mut h);
    markup.hint.hash(&mut h);
    focus.hash(&mut h);
    snip_render::motion_hash(motion, &mut h);
    if marks_owns_markup {
        snip_render::scan_motion_hash(motion, &mut h);
    } else {
        snip_render::chips_motion_hash(motion, &mut h);
    }
    motion.border_flash.map(f32::to_bits).hash(&mut h);
    if markup.hint.is_some() {
        motion.hint_fade.map(f32::to_bits).hash(&mut h);
    }
    motion.marks.hash_marks_into(&mut h);
    markup.extractor.is_some().hash(&mut h);
    if let Some(e) = &markup.extractor {
        e.glow
            .map(|g| [g.turn_deg, g.width_dip, g.opacity].map(f32::to_bits))
            .hash(&mut h);
        e.marks.hash(&mut h);
        e.lines.map(|(l, origin)| (l.id(), origin)).hash(&mut h);
    }
    markup.toast.hash(&mut h);
    markup.notice.hash(&mut h);
    markup.snap_guides.hash(&mut h);
    for b in &motion.blends {
        (b.id, b.from, b.t.to_bits()).hash(&mut h);
    }
    exiting.hash(&mut h);
    h
}

/// The lens of `s` as it looks at `now` ([`snip_render::LensMotion::look`]), placed on the
/// monitor of its pixel, over the rectangle selection shown (none for a freeform shape);
/// `None` while it is gone. Its dim is the overlay's, set per window.
fn lens_view(s: &Session, layout: &Layout, now: Instant) -> Option<LensView> {
    // Its pixel first, for its monitor's scale; then how it looks there.
    let at = s.lens.look(100, now)?.at;
    let m = layout.nearest(at);
    let look = s.lens.look(m.scale_percent, now)?;
    let readout = loupe::readout(look.at, layout);
    let lens = snip_render::lens(
        look.at,
        readout,
        m.bounds,
        m.scale_percent,
        look.magnification,
    );
    Some(LensView {
        lens,
        selection: shown_rect(&s.selection),
        dim: dim_for_theme(s.dark),
        opacity: look.opacity,
    })
}

/// The rectangle `selection` shows, as its outline and size label do: the one selected, or
/// the one being dragged out or moved by the keyboard; `None` for a freeform shape.
fn shown_rect(selection: &Selection) -> Option<Rect> {
    match selection.region() {
        Some(Region::Rect(r)) => Some(*r),
        Some(Region::Path(_)) => None,
        None => selection.dragging_rect(),
    }
}

/// Formats the selection's size label ("W × H", [`snip_render::size_text`]) when a
/// rectangle is shown or dragged.
fn format_size_label(selection: &Selection) -> Option<String> {
    shown_rect(selection).map(|r| snip_render::size_text(r.size()))
}

/// Whether the lens `l` would cover the size label `text` of `selection` (at the bar's
/// `scale`): its frame or its own label overlaps it.
fn label_covered(
    selection: &Selection,
    text: &str,
    l: &LensView,
    scale: u32,
    layout: &Layout,
) -> bool {
    let Some(r) = shown_rect(selection) else {
        return false;
    };
    let top = layout
        .nearest(Point {
            x: r.left,
            y: r.top,
        })
        .bounds
        .top;
    let label = size_label_at(text, r, top, scale);
    let overlaps = |a: RectF, b: RectF| {
        a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
    };
    overlaps(label, RectF::from(l.lens.frame)) || overlaps(label, l.lens.label)
}

/// Whether an overlay window at `window_bounds` is on the exact output covered by a
/// detected full-screen game. Returns false when no game is detected or its monitor rect
/// is unknown, so other monitors (e.g. a 60 Hz secondary display) are never affected.
pub(super) fn window_on_game_output(
    window_bounds: Rect,
    full_screen_game: Option<Option<Rect>>,
) -> bool {
    full_screen_game
        .flatten()
        .is_some_and(|monitor| monitor == window_bounds)
}

/// Whether `VblankClock::wait_until` should spin-wait on this window during a drag.
/// On an unfocused full-screen game output, FreeSync / VRR shifts refresh boundaries with
/// frame submissions rather than a crystal-locked vblank, so fixed-rate vblank prediction
/// triggers false-positive 1 ms UI-thread spin waits.
pub(super) fn use_vblank_guard(activation: super::Activation, on_game_output: bool) -> bool {
    !(activation == super::Activation::Unfocused && on_game_output)
}

/// Most recent time `w` submitted a visual update (either a `marks` swap-chain present or a
/// compositor `underlay` ink paint during a frame-driven drag).
fn last_submit_at(w: &Window) -> Option<Instant> {
    match (w.presented_at, w.underlay_paced_at) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    }
}

/// Whether `w` should wait during a `frame_driven` redraw instead of painting immediately.
///
/// Counts both `marks` presents and fresh `underlay` ink submissions so an unfocused
/// full-screen game's `1.25 * nominal_period` shortcut only fires when this output is
/// genuinely overdue, and applies independently per output.
fn window_waits_frame_driven(
    w: &Window,
    now: Instant,
    taker: Taker,
    game_ctx: Option<(super::Activation, Option<Option<Rect>>)>,
    pointer: Option<Point>,
) -> bool {
    let shown_yet = w.picture_shown || w.marks.presented.is_some();
    if !shown_yet {
        return false;
    }
    let cooldown = active_immediate_cooldown(w.immediate_cooldown_until, now).is_some();
    let held = cooldown || w.latch.is_some_and(|l| !l.due);
    if held {
        return true;
    }
    let since = last_submit_at(w).map(|at| now.saturating_duration_since(at));
    let game_input_due = taker == Taker::Input
        && game_ctx.is_some_and(|(activation, game)| {
            unfocused_game_input_due(
                activation,
                window_on_game_output(w.monitor.bounds, game),
                since,
                w.vblank.nominal_period(),
            )
        });
    let input_due = taker == Taker::Input && (w.vblank.input_frame_due(since) || game_input_due);
    let waits_for_marks = !w.signal_taken && w.marks.target.frame_waitable().is_some();
    let underlay_period = w
        .vblank
        .nominal_period()
        .unwrap_or(Duration::from_millis(16));
    let recent = |at: Option<Instant>| {
        at.is_some_and(|at| now.saturating_duration_since(at) < underlay_period)
    };
    // An idle window waits so only while the pointer is on another monitor: the one under
    // the pointer answers a move at once, as before.
    let idle = pointer.is_some_and(|p| !w.monitor.bounds.contains(p)) && recent(w.idle_paced_at);
    let waits_for_clock = w.signal_taken && (recent(w.underlay_paced_at) || idle);
    (waits_for_marks || waits_for_clock) && !w.commit_pending && !input_due
}

/// Whether input during a frame-driven drag on an unfocused full-screen game output should
/// bypass `all_wait` and present immediately (`Taker::Input` with `SyncInterval = 0`),
/// using the same known-refresh-rate and known-gap guard as [`use_immediate_present`].
pub(super) fn unfocused_game_input_due(
    activation: super::Activation,
    on_game_output: bool,
    since_present: Option<Duration>,
    nominal_period: Option<Duration>,
) -> bool {
    if activation != super::Activation::Unfocused || !on_game_output {
        return false;
    }
    let (Some(since), Some(period)) = (since_present, nominal_period) else {
        return false;
    };
    since >= period.mul_f64(1.25)
}

/// Returns the remaining per-window cooldown deadline when `now` has not yet reached
/// `deadline` (within `late_latch::DUE_SLACK`). Callers keep `deadline` on the window
/// across clean signals until it expires or a non-immediate present replaces it.
pub(super) fn active_immediate_cooldown(
    deadline: Option<Instant>,
    now: Instant,
) -> Option<Instant> {
    deadline.filter(|&until| now + late_latch::DUE_SLACK < until)
}

/// Whether the marks swap chain should present with `SyncInterval = 0`
/// (`present_immediate` / `present_parts_immediate`) rather than `SyncInterval = 1`:
/// - `unveiling`: the overlay's one-shot first visible frame on a newly shown window, so an
///   in-flight game VRR refresh cannot stall the first present (the D3D11 draw fence in
///   `unveil_wait` waits for the marks to finish drawing before `set_marks(1.0)` commits,
///   up to `UNVEIL_TRIES` turns before unveiling anyway).
/// - Repeated zero-interval presents are restricted to input-driven repaints
///   (`Taker::Input`, never pure animation ticks or unchanged frames) on the exact output
///   holding an unfocused full-screen game, only once that output's nominal refresh period
///   is known and a known gap since the previous present exceeds `1.25 * nominal_period`.
///   Because the game keeps Windows foreground, FreeSync stretches idle vblanks toward the
///   game's frame rate; bypassing the stretched vblank on input after an idle gap submits
///   the new pointer position immediately without spinning during animations.
fn use_immediate_present(
    unveiling: bool,
    taker: Taker,
    activation: super::Activation,
    on_game_output: bool,
    since_present: Option<Duration>,
    nominal_period: Option<Duration>,
) -> bool {
    if unveiling {
        return true;
    }
    if taker != Taker::Input || activation != super::Activation::Unfocused || !on_game_output {
        return false;
    }
    let (Some(since), Some(period)) = (since_present, nominal_period) else {
        return false;
    };
    since >= period.mul_f64(1.25)
}

/// The trace's `kind` of a frame painted while `press` is held ([`frame_trace`]).
fn trace_kind(press: Press) -> TraceKind {
    match press {
        Press::Selection => TraceKind::Select,
        Press::Markup => TraceKind::Markup,
        Press::Controls(_) | Press::Swallowed | Press::Chip(_) => TraceKind::Other,
    }
}

#[cfg(test)]
mod key_tests {
    use super::super::Activation::{self, Focused, Unfocused};
    use super::*;
    use crate::fixtures::rect;
    use snip_geometry::{Monitor, MonitorId};

    #[test]
    fn only_a_shown_picture_surface_can_take_the_clean_patch() {
        use snip_capture::CleanFit;

        let a = rect(10, 7, 37, 45);
        let b = rect(70, 65, 103, 87);
        let patch = Some(CleanFit::Pointer([a, b]));
        assert_eq!(clean_area(false, true, patch), None);
        assert_eq!(clean_area(true, false, patch), None);
        assert_eq!(clean_area(true, true, None), None);
        assert_eq!(clean_area(true, true, Some(CleanFit::Whole("HDR"))), None);
        assert_eq!(clean_area(true, true, patch), Some(a.union(&b)));
        assert_eq!(
            clean_area(true, true, Some(CleanFit::Pointer([a, Rect::default()]))),
            Some(a)
        );
    }

    #[test]
    fn a_picture_repair_paints_monitor_pixels_and_keeps_everything_outside() {
        use snip_geometry::Bitmap;
        use snip_render::{Backend, Renderer};

        let renderer = Renderer::new(Backend::Software).unwrap();
        let origin = rect(-420, -19, -100, 221);
        let area = rect(173, 64, 302, 193);
        let mut target = renderer.offscreen(origin.size()).unwrap();
        let mut first = Bitmap::new(origin.size());
        let mut next = first.clone();
        for (i, (a, b)) in first
            .bgra
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(next.bgra.as_chunks_mut::<4>().0)
            .enumerate()
        {
            let (x, y) = (i % 320, i / 320);
            a.copy_from_slice(&[x as u8, y as u8, 92, 255]);
            b.copy_from_slice(&[y as u8, x as u8, 193, 255]);
        }
        let image = renderer.image(&first).unwrap();
        assert_eq!(
            paint_bottom(&mut target, &image, origin, None).unwrap(),
            None
        );
        assert_eq!(target.read_back().unwrap(), first);
        let image = renderer.image(&next).unwrap();
        let drawn = paint_bottom(&mut target, &image, origin, Some(area)).unwrap();
        for y in area.top..area.bottom {
            let start = (y as usize * 320 + area.left as usize) * 4;
            let end = start + area.width() as usize * 4;
            first.bgra[start..end].copy_from_slice(&next.bgra[start..end]);
        }
        assert_eq!(target.read_back().unwrap(), first);
        assert_eq!(drawn, Some(area));

        // An invalid update falls back to the full image.
        let outside = rect(-1, 0, 40, 100);
        assert_eq!(
            paint_bottom(&mut target, &image, origin, Some(outside)).unwrap(),
            None
        );
        assert_eq!(target.read_back().unwrap(), next);
        check_repaired_view(&renderer, &mut target, origin, &next);
    }

    // Keep the original Direct2D view while Capture patches its texture in place.
    fn check_repaired_view(
        renderer: &snip_render::Renderer,
        target: &mut Target,
        bounds: Rect,
        scene: &snip_geometry::Bitmap,
    ) {
        use snip_capture::{CleanRequest, Frozen, read_region};

        let id = MonitorId(7);
        let layout = Layout::new(vec![Monitor {
            id,
            bounds,
            scale_percent: 150,
            hdr: false,
        }])
        .unwrap();
        for area in [
            rect(0, 0, 17, 7),
            rect(73, 89, 202, 218),
            rect(311, 221, 320, 240),
        ] {
            let mut first = scene.clone();
            for y in area.top..area.bottom {
                let i = (y as usize * bounds.width() as usize + area.left as usize) * 4;
                first.bgra[i..i + area.width() as usize * 4].fill(255);
            }
            let mut frozen =
                Frozen::from_pictures(&renderer.device(), &layout, std::slice::from_ref(&first))
                    .unwrap();
            frozen
                .clean_later_over(0, scene.clone(), None, area)
                .unwrap();
            let view = renderer.texture_image(frozen.texture(id).unwrap()).unwrap();
            paint_bottom(target, &view, bounds, None).unwrap();
            assert_eq!(target.read_back().unwrap(), first);
            let settled = frozen.refresh_display(CleanRequest::Wait, |_, _| {
                panic!("a patch keeps the first picture's texture")
            });
            assert_eq!(settled, [id]);
            let part = clean_area(true, true, frozen.notes()[0].clean_fit());
            assert_eq!(part, Some(area));
            assert_eq!(paint_bottom(target, &view, bounds, part).unwrap(), part);
            assert_eq!(target.read_back().unwrap(), *scene);
            assert_eq!(read_region(&frozen, &Region::Rect(bounds)).unwrap(), *scene);
        }
    }

    fn rectangle_frame() -> (Selection, Bar) {
        let monitor = Monitor {
            id: MonitorId(1),
            bounds: rect(0, 0, 1920, 1080),
            scale_percent: 150,
            hdr: false,
        };
        let bar = snip_render::capture_bar(&monitor, Mode::Rectangle, true, true, false, true);
        let layout = Layout::new(vec![monitor]).unwrap();
        (Selection::new(Mode::Rectangle, layout, Vec::new(), 8), bar)
    }

    #[test]
    fn hidden_pictures_and_frozen_exit_frames_skip_the_marks_hash() {
        let mut hashes = 0;
        let mut key = || {
            hashes += 1;
            7
        };
        assert_eq!(
            next_marks_key(true, false, false, false, None, &mut key),
            None
        );
        assert_eq!(
            next_marks_key(false, true, true, true, Some(1), &mut key),
            None
        );
        assert_eq!(hashes, 0);

        // A missing frame still needs painting, even during the exit.
        assert_eq!(
            next_marks_key(false, true, false, false, Some(7), || 7),
            Some(7)
        );
        assert_eq!(
            next_marks_key(false, false, true, false, Some(7), || 7),
            None
        );
        assert_eq!(
            next_marks_key(false, false, true, false, Some(1), || 7),
            Some(7)
        );
        assert_eq!(
            next_marks_key(false, false, true, true, Some(7), || 7),
            Some(7)
        );
    }

    /// The shared part hashed once serves every window of a pass: each window's key is the
    /// one made for it alone, and still tells their dims apart.
    #[test]
    fn a_shared_key_part_gives_each_window_its_own_key() {
        let (selection, bar) = rectangle_frame();
        let markup = MarkupView::default();
        let motion = Motion::SETTLED;
        let alone = |dim: f32| {
            frame_key(
                &selection, &bar, None, &markup, None, dim, &motion, false, false,
            )
        };
        let shared = frame_key_shared(&selection, &bar, None, &markup, None, &motion, false, false);
        assert_eq!(
            frame_key_finish(&shared, None, 0.5, false, &motion.marks),
            alone(0.5)
        );
        assert_eq!(
            frame_key_finish(&shared, None, 0.3, false, &motion.marks),
            alone(0.3)
        );
        assert_ne!(alone(0.5), alone(0.3));
    }

    /// On frame 1 of a zone-to-zone hover crossing, `bars_light` holds bar acrylic steady on
    /// the old zone while the zone line starts flying to the new one, so the marks layer's
    /// frame key stays unchanged even though `selection.revision()` incremented.
    #[test]
    fn hover_crossing_in_flight_keeps_frame_key_unchanged() {
        let (mut selection, bar) = rectangle_frame();
        let markup = MarkupView::default();
        let key = |selection: &Selection, motion: &Motion| {
            frame_key(
                selection, &bar, None, &markup, None, 0.5, motion, false, false,
            )
        };
        let zone_a = rect(100, 200, 500, 600);
        let zone_b = rect(600, 200, 1000, 600);
        assert!(selection.set_zone(Some(zone_a)));
        let before = key(&selection, &Motion::SETTLED);
        assert!(selection.set_zone(Some(zone_b)));
        let mut in_flight = Motion::SETTLED;
        in_flight.marks.light = Some(rect(200, 200, 600, 600));
        in_flight.marks.bars_light = Some(zone_a);
        let during_flight = key(&selection, &in_flight);
        assert_eq!(
            before, during_flight,
            "marks frame key must stay constant while bars_light holds the old zone"
        );
        let after_landing = key(&selection, &Motion::SETTLED);
        assert_ne!(
            before, after_landing,
            "marks frame key must update once the flight lands on zone_b"
        );
    }

    const HZ240: Option<Duration> = Some(Duration::from_micros(4_167));

    // The input wait and the actual present must agree on when a gap is long enough.
    #[track_caller]
    fn check_input_pacing(
        due: impl Fn(Activation, bool, Option<Duration>, Option<Duration>) -> bool,
    ) {
        let ms = |n| Some(Duration::from_millis(n));
        for (activation, on_game, gap, period, expected) in [
            (Focused, true, ms(20), HZ240, false),
            (Focused, true, ms(750), HZ240, false),
            (Unfocused, false, ms(20), HZ240, false),
            (Unfocused, false, ms(750), HZ240, false),
            // Fast 240 Hz bursts stay paced. A gap past 1.25 periods bypasses the wait.
            (Unfocused, true, ms(4), HZ240, false),
            (Unfocused, true, HZ240, HZ240, false),
            (Unfocused, true, ms(8), HZ240, true),
            (Unfocused, true, ms(750), HZ240, true),
            // Unknown rate must not assume 240 Hz. A missing gap also stays paced.
            (Unfocused, true, ms(16), None, false),
            (Unfocused, true, None, HZ240, false),
        ] {
            assert_eq!(
                due(activation, on_game, gap, period),
                expected,
                "{activation:?} game={on_game} gap={gap:?} period={period:?}"
            );
        }
    }

    #[test]
    fn immediate_present_runs_on_unveil_and_unfocused_game_vrr_gaps_only() {
        let one_ms = Some(Duration::from_millis(1));
        assert!(use_immediate_present(
            true,
            Taker::Input,
            Focused,
            false,
            one_ms,
            HZ240
        ));
        // Animation, timer, frame-signal and exit repaints never repeat SyncInterval=0.
        let gap = Some(Duration::from_millis(20));
        for taker in [Taker::Frame, Taker::Timer, Taker::LoopWait, Taker::Exit] {
            assert!(
                !use_immediate_present(false, taker, Unfocused, true, gap, HZ240),
                "{taker:?}"
            );
        }
        check_input_pacing(|activation, on_game, gap, period| {
            use_immediate_present(false, Taker::Input, activation, on_game, gap, period)
        });
    }

    #[test]
    fn mixed_60_and_240_hz_monitors_pace_only_the_game_output() {
        let mon_240 = rect(0, 0, 3840, 2160);
        let mon_60 = rect(3840, 0, 5760, 1080);
        let hz60 = Some(Duration::from_micros(16_667));
        let game_on_240 = Some(Some(mon_240));
        let game_on_60 = Some(Some(mon_60));
        assert!(window_on_game_output(mon_240, game_on_240));
        assert!(!window_on_game_output(mon_60, game_on_240));
        assert!(!window_on_game_output(mon_240, Some(None)));
        assert!(!window_on_game_output(mon_240, None));

        for (monitor, game, gap_ms, period, expected) in [
            (mon_240, game_on_240, 8, HZ240, true),
            (mon_60, game_on_240, 25, hz60, false),
            // On the 60 Hz output only gaps past 1.25 * 16.67 ms present immediately.
            (mon_60, game_on_60, 17, hz60, false),
            (mon_60, game_on_60, 22, hz60, true),
            (mon_240, game_on_60, 8, HZ240, false),
        ] {
            let on_game = window_on_game_output(monitor, game);
            let gap = Some(Duration::from_millis(gap_ms));
            assert_eq!(
                use_immediate_present(false, Taker::Input, Unfocused, on_game, gap, period),
                expected,
                "monitor={monitor:?} game={game:?} gap={gap_ms}ms period={period:?}"
            );
        }
    }

    #[test]
    fn vblank_guard_skips_unfocused_game_output_only() {
        assert!(!use_vblank_guard(Unfocused, true));
        assert!(use_vblank_guard(Unfocused, false));
        assert!(use_vblank_guard(Focused, true));
        assert!(use_vblank_guard(Focused, false));
    }

    #[test]
    fn unfocused_game_input_due_and_immediate_cooldown_gate_drag_start_without_double_present() {
        check_input_pacing(unfocused_game_input_due);

        // After an immediate Present(0), an immediate frame_waitable re-signal or early move
        // (< 1 period) keeps the deadline active until 1 nominal period later.
        let t0 = Instant::now();
        let deadline = Some(t0 + Duration::from_micros(4_167));
        assert_eq!(
            active_immediate_cooldown(deadline, t0 + Duration::from_micros(100)),
            deadline
        );
        assert_eq!(
            active_immediate_cooldown(deadline, t0 + Duration::from_millis(5)),
            None
        );
        assert_eq!(
            active_immediate_cooldown(None, t0 + Duration::from_micros(100)),
            None
        );
    }

    #[test]
    fn compositor_remaining_tracks_entrance_opacity_and_light_fades() {
        let t0 = Instant::now();
        let target = rect(1190, 907, 1804, 1339);
        let entering = snip_render::ZoneLineView {
            rect: target,
            target,
            entrance: Some(t0),
            opacity: snip_render::LineOpacity {
                from: 0.0,
                to: 1.0,
                since: t0,
            },
        };
        let rem0 = compositor_remaining(
            t0,
            false,
            None,
            DIM_TIME,
            None,
            None,
            None,
            Some(entering),
            150,
            Duration::ZERO,
        );
        assert!(rem0 >= snip_render::MARKS_FADE);
        // After the entrance scale-in and opacity fade have elapsed, remaining is zero.
        let rem_done = compositor_remaining(
            t0 + Duration::from_secs(2),
            false,
            None,
            DIM_TIME,
            None,
            None,
            None,
            Some(entering),
            150,
            Duration::ZERO,
        );
        assert_eq!(rem_done, Duration::ZERO);
        // An incoming light-cover fade contributes its remaining duration even with a landed line.
        let landed = snip_render::ZoneLineView {
            rect: target,
            target,
            entrance: None,
            opacity: snip_render::LineOpacity::full(t0),
        };
        let light_fade = snip_render::LightFade {
            rect: target,
            opacity: 1.0,
            from: 1.0,
            to: 0.0,
            since: t0,
        };
        let rem_light = compositor_remaining(
            t0 + Duration::from_millis(20),
            false,
            None,
            DIM_TIME,
            None,
            None,
            Some(light_fade),
            Some(landed),
            150,
            Duration::ZERO,
        );
        assert!(rem_light > Duration::ZERO);
        // A landed line with no fades has zero remaining compositor motion.
        let rem_idle = compositor_remaining(
            t0,
            false,
            None,
            DIM_TIME,
            None,
            None,
            None,
            Some(landed),
            150,
            Duration::ZERO,
        );
        assert_eq!(rem_idle, Duration::ZERO);
    }

    #[test]
    fn unveil_skip_switch_is_opt_in() {
        use std::ffi::OsStr;
        assert!(!unveil_skip_wanted(None));
        assert!(!unveil_skip_wanted(Some(OsStr::new(""))));
        assert!(!unveil_skip_wanted(Some(OsStr::new("0"))));
        assert!(!unveil_skip_wanted(Some(OsStr::new("true"))));
        assert!(unveil_skip_wanted(Some(OsStr::new("1"))));
    }
}
