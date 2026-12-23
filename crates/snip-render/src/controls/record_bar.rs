//! What shows while a recording runs, and just before: the Start bar and the record bar
//! beside the zone, and the accent border around it.
//!
//! The Start bar and the record bar are one bar in two states: the same place (where the
//! Quick markup toolbar goes), the same right edge, the same slots. In front, a slot holds
//! the zone's size after a zone glyph (Start bar) or the elapsed time after a pulsing red
//! dot (record bar; while paused, an amber pause mark and the dimmed time, the word
//! "Paused" taking turns with the time so the state reads at a glance). Each slot is
//! fitted to what it shows ([`start_slot_px`], [`record_slot_px`]): when that needs
//! another width, the right edge stays fixed and the bar's left edge moves with the slot
//! ([`record_bar_with_slot`]): the Start bar's slot glides there as its zone is resized
//! ([`slot_glide_share`]); the record bar, in a window of its own, changes to a second
//! window laid out at the new width (the handover, the time gaining a digit, a pause or
//! resume), as a window that shows is never resized. Then the
//! system sound and microphone switches; then Close and Start, or Pause, Discard and Stop:
//! Discard where Close was and Stop where Start was, so the pointer that pressed Start
//! rests on Stop.
//! Both are the capture bar's kind of thing: the same panel, buttons, dividers, switches
//! and tooltips. Labels are Snipping Tool's. While the record bar records with the
//! microphone on, the microphone's switched-on mark follows how loud it is ([`MicMeter`]).

use std::time::{Duration, Instant};

use snip_geometry::design::motion as table;
use snip_geometry::video::{even_size, recording_zone};
use snip_geometry::{Mode, Rect, RectF, Size, dip_to_px};

use super::capture_bar::{CANCEL_RECORDING, PAUSE_GLYPH, START_LABEL, STRIP_GAP_DIP, new_control};
use super::chip::paint_accent_button_from;
use super::layout::{BUTTON_DIP, Group, place_toolbar, row};
use super::motion::shown_state;
use super::paint::{
    BAR_RADIUS_DIP, GlyphFade, Insides, Theme, acrylic_layers, fade, glyph, labelled_fill,
    paint_bar_button, paint_bar_insides, paint_labelled_insides, theme,
};
use super::{Bar, Control, ControlId, ControlState, Menu, Motion};
use crate::controls::preview::Surface;
use crate::easing::decelerate;
use crate::painter::{ICON_FONT, Painter, TextAlign, TextStyle, UI_FONT, measure_width};
use crate::renderer::{Dot, DotOpacity, pulse_opacity};

mod scroll_bar;
pub(crate) use scroll_bar::DONE_LABEL;
pub use scroll_bar::{
    SCROLL_BAR_NAME, SCROLL_RAIL_DIP, SCROLL_RAIL_GAP_DIP, ScrollBarState, ScrollBarView,
    ScrollRail, ScrollWho, paint_scroll_bar, paint_scroll_rail, scroll_bar, scroll_rail_spans,
    scroll_slot_px, scroll_slot_text,
};

/// The microphone switch's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RecMic {
    /// Recorded: the switch is on ("Mute microphone").
    On,
    /// Not recorded: the switch is off ("Unmute microphone").
    Off,
    /// Cannot be recorded: the switch is greyed, its tooltip the reason ("We don't have
    /// access to your microphone." when blocked, "No microphone found" when there is none).
    Unavailable(&'static str),
}

/// What the record bar shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RecordBarState {
    /// The recording is paused.
    pub paused: bool,
    /// How much has been recorded, in milliseconds.
    pub elapsed_ms: u64,
    /// The system sound is recorded.
    pub system_sound: bool,
    /// The microphone switch.
    pub mic: RecMic,
}

/// What the Start bar shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StartBarState {
    /// The size the video will have, in physical pixels ([`start_size`]).
    pub size: Size,
    /// The system sound will be recorded.
    pub system_sound: bool,
    /// The microphone switch.
    pub mic: RecMic,
}

/// The size a recording of `zone` has: its part on the monitor holding most of it (of
/// `monitors`), each side rounded down to even, as video needs.
pub fn start_size(zone: Rect, monitors: &[Rect]) -> Size {
    let part = recording_zone(zone, monitors).map_or(zone, |(_, r)| r);
    even_size(part.size())
}

/// Width of the zone border, in DIPs: just outside the zone.
pub const BORDER_DIP: f32 = 2.0;
/// How far [`paint_border`] paints past its rectangle, in pixels on each side: the dark
/// hairline outside the accent (the window holding it needs this much more).
pub const BORDER_REACH_PX: i32 = 1;
/// The border's outer corner radius, in DIPs.
const BORDER_RADIUS_DIP: f32 = 3.0;
/// The hairlines that keep the border visible on white and on accent-coloured content:
/// black at 32 % outside it, at 22 % inside it.
const HAIRLINE_OUTSIDE: [u8; 4] = [0x00, 0x00, 0x00, 0x52];
const HAIRLINE_INSIDE: [u8; 4] = [0x00, 0x00, 0x00, 0x38];
/// How long the border takes to go to half (paused) and back, on [`decelerate`], in
/// milliseconds.
pub const BORDER_FADE_MS: u64 = table::NORMAL_MS;

/// Width of the front slot, in DIPs, should DirectWrite fail to measure its text: the
/// mark and the zone's size up to "7680 × 4320" fit. Otherwise the slot is fitted to its
/// text ([`start_slot_px`], [`record_slot_px`]).
const SLOT_DIP: f32 = 120.0;
/// How long the front slot's width takes to glide from one width to the next, on
/// [`decelerate`], in milliseconds.
pub const SLOT_GLIDE_MS: u64 = table::NORMAL_MS;
/// Width of the labelled buttons' cells, Start and Stop, in DIPs. The fill stands 4 DIPs
/// in from the cell on every side ([`super::paint::labelled_fill`]): 76 DIPs wide, room
/// for the glyph, 8 DIPs, the label and WinUI's 11-DIP button padding on each side.
pub(crate) const LABELLED_DIP: f32 = 84.0;
/// The label on Stop; its tooltip is the control's.
pub(crate) const STOP_LABEL: &str = "Stop";
/// The Start bar's mark in the front slot: RectangularClipping, as Rectangle mode's.
const ZONE_GLYPH: char = '\u{F407}';
/// In the time slot: the mark's column (left edge and width) and where the text starts,
/// in DIPs from the slot's left edge; the text's size.
const MARK_LEFT_DIP: f32 = 12.0;
const MARK_DIP: f32 = 12.0;
const TEXT_LEFT_DIP: f32 = 32.0;
const TIME_TEXT_DIP: f32 = 14.0;
/// How far text is raised from DirectWrite's vertical centre, in DIPs (as a menu label).
const TEXT_RAISE_DIP: f32 = 1.0;
/// The recording dot (SystemFillColorCritical): its diameter, and the halo of the same
/// colour at 22 % around it, in DIPs.
const DOT_DIP: f32 = 8.0;
const HALO_DIP: f32 = 3.0;
const HALO_ALPHA: f32 = 0.22;
/// The dot's pulse, the bar's one looping motion: the table's pulse, opacity 1 to
/// [`table::PULSE_LOW`] and back over [`table::PULSE_MS`], easing in and out.
const PULSE_LOW: f32 = table::PULSE_LOW;
/// While paused: the mark (`F8AE`, a filled pause) and the word that takes
/// turns with the time, each shown 1 s, cross-fading over the table's fast 167 ms.
const PAUSED_MARK: char = '\u{F8AE}';
const PAUSED_TEXT: &str = "Paused";
const PAUSED_TURN_MS: u64 = 1_000;
const PAUSED_FADE_MS: f32 = table::FAST_MS as f32;
/// A pause or resume cross-fades the pause glyph and the mark over the table's faster
/// 83 ms.
const STATE_FADE_MS: f32 = table::FASTER_MS as f32;
/// Play, on the record bar while paused ("Resume recording").
const PLAY_GLYPH: char = '\u{E768}';
/// The time while paused: TextFillColorTertiary, so it reads as greyed in both themes.
const PAUSED_TEXT_DARK: [u8; 4] = [0xff, 0xff, 0xff, 0x8b];
const PAUSED_TEXT_LIGHT: [u8; 4] = [0x00, 0x00, 0x00, 0x72];
/// How often the time slot is repainted while the dot pulses, in milliseconds: 30 a
/// second. The pulse changes the dot's opacity by under 4 % between two such frames,
/// which no eye tells from the display's own rate, and the bar's window paints half as
/// often or less.
pub const PULSE_FRAME_MS: u64 = 33;
/// When the time slot is repainted again during a cross-fade, in milliseconds: at once, so
/// on the display's next frame. The window's loop paces such frames on the compositor's
/// clock, as it does the bar's other motion: a fade of 83 ms gets twenty steps on a 240 Hz
/// display, not five. It costs a repaint of the slot alone each frame, for the fade's
/// length only.
const NEXT_FRAME_MS: u64 = 0;
/// The microphone's level line: the quietest peak it shows, in dBFS (quieter leaves the
/// mark at rest; 0 dBFS widens it all the way), and how fast it follows a louder peak and
/// a quieter one (time constants, in milliseconds).
const METER_FLOOR_DB: f32 = -50.0;
const METER_ATTACK_MS: f32 = 40.0;
const METER_RELEASE_MS: f32 = 300.0;

/// The record bar's name, for its window's title and Narrator (`RecordingToolbarWindowName`).
pub const RECORD_BAR_NAME: &str = "Recording toolbar";

/// `ms` of recording as Snipping Tool's clock reads: "0:07", "12:03",
/// "1:02:03". Whole seconds, rounded down.
pub fn format_elapsed(ms: u64) -> String {
    ElapsedText::of(ms).as_str().to_owned()
}

/// A clock or clip readout on the stack. Even at u64::MAX the time with milliseconds
/// takes 23 bytes and the frame count with its separator and unit takes 31.
#[derive(Default)]
pub(super) struct ElapsedText {
    buf: [u8; 32],
    len: usize,
}

impl ElapsedText {
    pub(super) fn of(ms: u64) -> ElapsedText {
        Self::prefixed("", ms)
    }

    pub(super) fn prefixed(prefix: &str, ms: u64) -> ElapsedText {
        let s = ms / 1_000;
        let (h, m, sec) = (s / 3_600, (s / 60) % 60, s % 60);
        let mut t = Self::default();
        t.append(prefix);
        if h > 0 {
            t.number(h, 1);
            t.push(b':');
            t.number(m, 2);
        } else {
            t.number(m, 1);
        }
        t.push(b':');
        t.number(sec, 2);
        t
    }

    pub(super) fn exact(ms: u64) -> Self {
        let mut t = Self::of(ms);
        t.push(b'.');
        t.number(ms % 1000, 3);
        t
    }

    pub(super) fn append(&mut self, text: &str) {
        for b in text.bytes() {
            self.push(b);
        }
    }

    fn push(&mut self, b: u8) {
        if let Some(slot) = self.buf.get_mut(self.len) {
            *slot = b;
            self.len += 1;
        }
    }

    /// `n` in decimal, at least `digits` digits (zeros in front).
    pub(super) fn number(&mut self, n: u64, digits: usize) {
        let mut rev = [0u8; 20];
        let (mut n, mut count) = (n, 0);
        while (n > 0 || count < digits) && count < rev.len() {
            rev[count] = b'0' + (n % 10) as u8;
            n /= 10;
            count += 1;
        }
        for i in (0..count).rev() {
            self.push(rev[i]);
        }
    }

    pub(super) fn as_str(&self) -> &str {
        std::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }

    /// The same text with every digit a "0": as wide as any time with as many digits.
    fn zeroed(mut self) -> ElapsedText {
        for b in &mut self.buf[..self.len] {
            if b.is_ascii_digit() {
                *b = b'0';
            }
        }
        self
    }
}

/// The width of the Start bar's front slot for a zone recorded at `size`, at
/// `scale_percent`, in pixels: the mark's column and the text's start, then the size as
/// "1280 × 720" with every digit measured as "0", then as much room on the right as the
/// mark has on its left. So it changes only when a side gains or loses a digit.
pub fn start_slot_px(size: Size, scale_percent: u32) -> i32 {
    let text = zeroed(&size_text(size));
    fitted_slot_px(&[&text], scale_percent)
}

/// The width of the record bar's front slot at `scale_percent`, in pixels, for what it
/// shows `elapsed_ms` into a recording: while recording, the time with every digit
/// measured as "0"; while `paused`, the wider of that and "Paused", the two taking turns.
/// The mark's column and the text's start as on the Start bar, and as much room on the
/// right as the mark has on its left. So it changes only when the time gains a digit or
/// at a pause or resume ([`slot_fit_key`]), never from second to second.
pub fn record_slot_px(elapsed_ms: u64, paused: bool, scale_percent: u32) -> i32 {
    let time = ElapsedText::of(elapsed_ms).zeroed();
    if paused {
        fitted_slot_px(&[PAUSED_TEXT, time.as_str()], scale_percent)
    } else {
        fitted_slot_px(&[time.as_str()], scale_percent)
    }
}

/// A front slot as wide as the widest of `texts` needs, in pixels; [`SLOT_DIP`] should
/// DirectWrite fail to measure.
fn fitted_slot_px(texts: &[&str], scale_percent: u32) -> i32 {
    let style = slot_text_style(scale_percent);
    let widest = texts.iter().try_fold(0.0f32, |wide, s| {
        measure_width(s, &style).map(|w| wide.max(w))
    });
    let px = |dip: f32| dip_to_px(dip, scale_percent);
    match widest {
        Some(w) => px(TEXT_LEFT_DIP) + w.ceil() as i32 + px(MARK_LEFT_DIP),
        None => px(SLOT_DIP),
    }
}

/// `s` with every digit a "0".
fn zeroed(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_digit() { '0' } else { c })
        .collect()
}

/// A size as every label in Facet writes it: "1280 × 720", the multiplication sign with
/// thin spaces around it. The Start bar's zone size, the overlay's size label.
pub fn size_text(size: Size) -> String {
    format!("{}\u{2009}\u{D7}\u{2009}{}", size.w, size.h)
}

/// What [`record_slot_px`] depends on: two moments with the same key have the same slot
/// width.
pub fn slot_fit_key(elapsed_ms: u64, paused: bool) -> usize {
    ElapsedText::of(elapsed_ms).len * 2 + usize::from(paused)
}

/// How far the front slot's width has glided `since_ms` after the glide began: over
/// [`SLOT_GLIDE_MS`] on [`decelerate`], at once with Windows' "Animation effects" off
/// (`animate` false).
pub fn slot_glide_share(since_ms: u64, animate: bool) -> f32 {
    if animate {
        decelerate(since_ms as f32 / SLOT_GLIDE_MS as f32)
    } else {
        1.0
    }
}

/// The front slot's width `share` of the way from `from` to `to` pixels, in whole pixels.
pub fn glide_slot_px(from: i32, to: i32, share: f32) -> i32 {
    from + ((to - from) as f32 * share.clamp(0.0, 1.0)).round() as i32
}

/// The zone border's rectangle: `zone` grown by [`BORDER_DIP`] on every side, at `scale`
/// percent.
pub fn border_rect(zone: Rect, scale_percent: u32) -> Rect {
    let w = dip_to_px(BORDER_DIP, scale_percent);
    Rect {
        left: zone.left - w,
        top: zone.top - w,
        right: zone.right + w,
        bottom: zone.bottom + w,
    }
}

/// Paints the zone border in `rect` (from [`border_rect`]): a [`BORDER_DIP`] band of
/// `accent` (AccentFillColorDefault, `[b, g, r, a]`; at half its alpha while paused, see
/// [`border_opacity`]) with rounded outer corners, a dark hairline outside it and a fainter
/// one inside it, faded with the accent. It reaches [`BORDER_REACH_PX`] past `rect`.
pub fn paint_border(p: &mut Painter<'_>, rect: Rect, scale_percent: u32, accent: [u8; 4]) {
    let px = |dip: f32| dip_to_px(dip, scale_percent) as f32;
    let (w, radius) = (px(BORDER_DIP), px(BORDER_RADIUS_DIP));
    let a = f32::from(accent[3]) / 255.0;
    let r = RectF::from(rect);
    p.stroke_round_rect(r.grow(0.5), radius + 0.5, 1.0, fade(HAIRLINE_OUTSIDE, a));
    p.stroke_round_rect(r.grow(-w / 2.0), radius - w / 2.0, w, accent);
    let inner = (radius - w - 0.5).max(0.0);
    p.stroke_round_rect(r.grow(-w - 0.5), inner, 1.0, fade(HAIRLINE_INSIDE, a));
}

/// The border's opacity (1.0 recording, 0.5 paused), `since_change` milliseconds after the
/// last pause or resume (`None`: neither yet), blending over 250 ms; at once with Windows'
/// "Animation effects" off (`animate` false).
pub fn border_opacity(paused: bool, since_change: Option<u64>, animate: bool) -> f32 {
    let k = match since_change {
        Some(t) if animate => decelerate(t as f32 / BORDER_FADE_MS as f32),
        _ => 1.0,
    };
    if paused { 1.0 - 0.5 * k } else { 0.5 + 0.5 * k }
}

fn control(id: ControlId, state: ControlState) -> Control {
    new_control(id, state)
}

/// The record bar ("Recording toolbar") for `zone`, kept inside `area` (the monitor's work
/// area), at `scale_percent`: the time slot ([`ControlId::RecTime`], never a button, fitted
/// to the time: [`record_slot_px`]); the system sound and microphone switches, in the look
/// of Quick markup's switch (checked when on); Pause or Resume, Discard, and Stop with its
/// label. It has the [`start_bar`]'s right edge and place, its switches on the Start bar's,
/// Discard on Close's cell and Stop on Start's. Its menu is empty.
pub fn record_bar(zone: Rect, area: Rect, scale_percent: u32, state: &RecordBarState) -> Bar {
    let slot = record_slot_px(state.elapsed_ms, state.paused, scale_percent);
    record_bar_with_slot(zone, area, scale_percent, state, slot)
}

/// The [`record_bar`] with its front slot `slot_px` pixels wide, as it is while the slot
/// glides from one width to another: every cell but the slot where the [`start_bar`] for
/// `zone` (its size rounded down to even, [`start_size`]) has it, the bar's right edge on
/// the Start bar's, its left edge and the slot moving with the width.
pub fn record_bar_with_slot(
    zone: Rect,
    area: Rect,
    scale_percent: u32,
    state: &RecordBarState,
    slot_px: i32,
) -> Bar {
    let mut pause = control(ControlId::RecPause, ControlState::Normal);
    if state.paused {
        pause.tooltip = "Resume recording";
        pause.icon = PLAY_GLYPH;
    }
    recording_row(
        (control(ControlId::RecTime, ControlState::Disabled), slot_px),
        start_slot_px(even_size(zone.size()), scale_percent),
        sound_switches(state.system_sound, state.mic),
        vec![
            (pause, BUTTON_DIP),
            (
                control(ControlId::RecDiscard, ControlState::Normal),
                BUTTON_DIP,
            ),
            (
                control(ControlId::RecStop, ControlState::Normal),
                LABELLED_DIP,
            ),
        ],
        (zone, area, scale_percent),
    )
}

/// The record bar as it looks while counting down: fitted to `00:00` (`elapsed_ms = 0`,
/// not paused) with Pause disabled, matching [`ControlBar::enter_counting`] to the pixel.
pub fn record_bar_counting(
    zone: Rect,
    area: Rect,
    scale_percent: u32,
    state: &RecordBarState,
) -> Bar {
    let slot = record_slot_px(0, false, scale_percent);
    let mut bar = record_bar_with_slot(zone, area, scale_percent, state, slot);
    if let Some(c) = bar
        .controls
        .iter_mut()
        .find(|c| c.id == ControlId::RecPause)
    {
        c.state = ControlState::Disabled;
    }
    bar
}

/// The Start bar of a recording zone ("Recording toolbar"): the zone's size
/// ([`ControlId::RecZoneSize`], never a button, its slot fitted to it: [`start_slot_px`]);
/// the system sound and microphone switches as on the record bar; Close ("Cancel
/// recording (Esc)") and the accent Start button. It is the [`record_bar`]'s twin: the
/// same right edge and place, where the Quick markup toolbar goes ([`place_toolbar`] 8
/// DIPs from `zone`, inside `area`), with Pause greyed. Its menu is empty and never opens.
pub fn start_bar(zone: Rect, area: Rect, scale_percent: u32, state: &StartBarState) -> Bar {
    let slot = start_slot_px(state.size, scale_percent);
    start_bar_with_slot(zone, area, scale_percent, state, slot)
}

/// The [`start_bar`] with its front slot `slot_px` pixels wide, as it is while the slot
/// glides to the width of a new size: every cell but the slot where the fitted Start bar
/// has it, its right edge too, its left edge and the slot moving with the width.
pub fn start_bar_with_slot(
    zone: Rect,
    area: Rect,
    scale_percent: u32,
    state: &StartBarState,
    slot_px: i32,
) -> Bar {
    let mut close = control(ControlId::Close, ControlState::Normal);
    close.tooltip = CANCEL_RECORDING;
    recording_row(
        (
            control(ControlId::RecZoneSize(state.size), ControlState::Disabled),
            slot_px,
        ),
        start_slot_px(state.size, scale_percent),
        sound_switches(state.system_sound, state.mic),
        vec![
            // Greyed, as on the record bar while the recording counts down.
            (
                control(ControlId::RecPause, ControlState::Disabled),
                BUTTON_DIP,
            ),
            (close, BUTTON_DIP),
            (
                control(ControlId::RecStart, ControlState::Normal),
                LABELLED_DIP,
            ),
        ],
        (zone, area, scale_percent),
    )
}

/// The system sound and microphone switches.
fn sound_switches(system_sound: bool, mic: RecMic) -> Vec<(Control, f32)> {
    let mut sound = control(ControlId::RecSystemSound, ControlState::Checked);
    if !system_sound {
        // `MutedSystemAudioButtonLabel`; Mute.
        sound.tooltip = "Unmute system audio";
        sound.icon = '\u{E74F}';
        sound.state = ControlState::Normal;
    }
    let mut m = control(ControlId::RecMicrophone, ControlState::Normal);
    match mic {
        RecMic::On => {
            // `UnmutedMicrophoneButtonLabel`; Microphone.
            m.tooltip = "Mute microphone";
            m.icon = '\u{E720}';
            m.state = ControlState::Checked;
        }
        RecMic::Off => {}
        RecMic::Unavailable(reason) => {
            m.tooltip = reason;
            m.icon = '\u{EC54}';
            m.state = ControlState::Disabled;
        }
    }
    vec![(sound, BUTTON_DIP), (m, BUTTON_DIP)]
}

/// The bar both [`start_bar`] and [`record_bar`] are: `slot` (as wide as the pixels
/// given), the `switches`, the `actions`, split by dividers, at the scale given. The fitted
/// Start bar's rectangle (its slot `anchor_px` wide) is placed by [`place_toolbar`] for
/// `zone` inside `area`, [`STRIP_GAP_DIP`] from the zone, and this bar shares its right
/// edge and top, kept inside `area`.
fn recording_row(
    (slot, slot_px): (Control, i32),
    anchor_px: i32,
    switches: Vec<(Control, f32)>,
    actions: Vec<(Control, f32)>,
    (zone, area, scale_percent): (Rect, Rect, u32),
) -> Bar {
    let group = |controls| Group {
        controls,
        track: false,
    };
    // The width in DIPs that comes back to `slot_px` pixels.
    let slot_dip = slot_px as f32 * 100.0 / scale_percent.max(1) as f32;
    let groups = vec![
        group(vec![(slot, slot_dip)]),
        group(switches),
        group(actions),
    ];
    let (rect, controls) = row(groups, scale_percent, 0, 0);
    let width = rect.right - rect.left;
    let start_width = width + anchor_px - slot_px;
    let start = Size {
        w: u32::try_from(start_width).unwrap_or(0),
        h: rect.size().h,
    };
    let gap = dip_to_px(STRIP_GAP_DIP, scale_percent);
    let placed = place_toolbar(zone, start, area, gap);
    let at = snip_geometry::Point {
        x: (placed.x + start_width - width).max(area.left),
        y: placed.y,
    };
    let bar = Bar {
        rect,
        controls,
        scale_percent,
        mode: Mode::Rectangle,
        menu: Menu::none(),
        menu_aside: None,
        ink: Vec::new(),
    };
    bar.translate(at.x - rect.left, at.y - rect.top)
}

/// The record bar at one moment.
#[derive(Debug, Clone, Copy)]
pub struct RecordBarView<'a> {
    /// The bar, from [`record_bar`] with `state`; its buttons carry their hover and press.
    pub bar: &'a Bar,
    /// What it shows.
    pub state: &'a RecordBarState,
    /// Milliseconds since the recording began, or since the last pause or resume: the
    /// dot's pulse, "Paused" taking turns with the time, and the change's cross-fade.
    pub since_ms: u64,
    /// The current state began with a pause or resume (not with the recording's start), so
    /// the pause glyph and the mark cross-fade from the other state's.
    pub changed: bool,
    /// "Paused"'s share of the time slot when the last resume came ([`paused_word_share`]),
    /// which fades out over the resume's cross-fade; 0.0 otherwise.
    pub word_from: f32,
    /// Windows' dark mode.
    pub dark: bool,
    /// The accent, `[b, g, r, a]`: switched-on switches.
    pub accent: [u8; 4],
    /// What is under the bar: Windows' material ([`Surface::System`]), its flat colour, or
    /// nothing (the bar paints an opaque panel).
    pub surface: Surface,
    /// The button with the keyboard focus.
    pub focus: Option<ControlId>,
    /// Hover and press blends of the buttons ([`Motion::SETTLED`]: none).
    pub motion: &'a Motion,
    /// Windows' "Animation effects": off, nothing pulses or cross-fades.
    pub animate: bool,
    /// The Start bar this bar takes over from, while it turns into this one.
    pub handover: Option<Handover<'a>>,
    /// How far the switched-on microphone's mark reaches out with the level, 0.0 (at rest)
    /// to 1.0 ([`MicMeter::reach`]).
    pub mic_level: f32,
    /// The recording dot shows in a layer of its own ([`record_dot`],
    /// [`crate::Target::show_dot`]), which pulses it by itself: the painting leaves it out,
    /// and the time slot needs no frames for the pulse.
    pub dot_layer: bool,
}

/// The Start bar a record bar takes over from where it was ([`start_bar`], the same place
/// and right edge), and how far the change has got.
#[derive(Debug, Clone, Copy)]
pub struct Handover<'a> {
    /// The Start bar, placed as the record bar is.
    pub start: &'a Bar,
    /// The record bar's share: 0.0 looks exactly like the Start bar (the record bar's first
    /// window, until a window laid out as the record bar replaces it), 1.0 is the record
    /// bar; between, what differs (the front slot, Close into Discard, Start's glyph and
    /// label into Stop's) is blended.
    pub share: f32,
}

/// Paints the record bar of `view`: its surface (acrylic layers over Windows' material for
/// [`Surface::System`], all of it for [`Surface::Solid`]), its buttons as the capture bar's,
/// and the time slot. The window it is in enters, leaves and moves it as a whole.
///
/// Paint it whole when the bar or its buttons change (a hover, a press, a switch, pause or
/// resume); between those, [`paint_time_slot`] repaints only the time, as often as
/// [`time_slot_repaint_ms`] says.
pub fn paint_record_bar(p: &mut Painter<'_>, view: &RecordBarView<'_>) {
    surface(p, view);
    if let Some(h) = view.handover.filter(|h| h.share < 1.0) {
        paint_handover(p, view, &h);
        return;
    }
    paint_insides(p, view);
}

/// Paints only the record bar's controls and time slot (no background surface), for use
/// inside a morphing acrylic pill during the overlay-to-recording hand-off.
pub(crate) fn paint_record_bar_insides(
    p: &mut Painter<'_>,
    bar: &Bar,
    state: &RecordBarState,
    dark: bool,
    accent: [u8; 4],
) {
    let view = RecordBarView {
        bar,
        state,
        since_ms: 0,
        changed: false,
        word_from: 0.0,
        dark,
        accent,
        surface: Surface::Solid,
        focus: None,
        motion: &Motion::SETTLED,
        animate: false,
        handover: None,
        mic_level: 0.0,
        dot_layer: false,
    };
    paint_insides(p, &view);
}

/// Paints a Start bar (`from`) morphing in place into the counting record bar (`to`) inside
/// the already-clipped morphing acrylic pill `panel` at eased progress `t` (`0.0..=1.0`).
///
/// Shared right-anchored controls (`RecSystemSound`, `RecMicrophone`, dividers, disabled
/// `RecPause`) and the accent fill of the `Start`/`Stop` button stay at 100 % opacity with
/// zero mid-morph dip; only the front slot (`RecZoneSize` -> `RecTime`), `Close` -> `Discard`,
/// and the `Start` -> `Stop` glyph/label cross-fade.
#[allow(
    clippy::too_many_arguments,
    reason = "renders a partitioned Start-to-Record pill morph frame"
)]
pub(crate) fn paint_start_to_record_morph(
    p: &mut Painter<'_>,
    from: &Bar,
    to: &Bar,
    state: &RecordBarState,
    panel: RectF,
    t: f32,
    dark: bool,
    accent: [u8; 4],
) -> bool {
    let cell = |bar: &Bar, id: ControlId| {
        bar.controls
            .iter()
            .find(|c| c.id == id)
            .map(|c| RectF::from(c.rect))
    };
    let (Some(slot), Some(discard), Some(stop)) = (
        cell(to, ControlId::RecTime),
        cell(to, ControlId::RecDiscard),
        cell(to, ControlId::RecStop),
    ) else {
        return false;
    };
    let Some(stop_ctrl) = to.controls.iter().find(|c| c.id == ControlId::RecStop) else {
        return false;
    };
    let Some(start_ctrl) = from.controls.iter().find(|c| c.id == ControlId::RecStart) else {
        return false;
    };
    let zone_slot = from
        .controls
        .iter()
        .find(|c| matches!(c.id, ControlId::RecZoneSize(_)))
        .map(|c| RectF::from(c.rect));

    let out_alpha = (1.0 - t * 2.1).clamp(0.0, 1.0);
    let in_alpha = ((t - 0.28) / 0.72).clamp(0.0, 1.0);
    let from_dx = panel.right - from.rect.right as f32;
    let from_dy = panel.top - from.rect.top as f32;
    let to_dx = panel.right - to.rect.right as f32;
    let to_dy = panel.top - to.rect.top as f32;
    let from_left_dx = panel.left - from.rect.left as f32;
    let to_left_dx = panel.left - to.rect.left as f32;

    let slot_right = slot.right + to_dx;
    let discard_left = discard.left + to_dx;
    let stop_left = stop.left + to_dx;

    let front = RectF {
        left: panel.left,
        top: panel.top,
        right: slot_right,
        bottom: panel.bottom,
    };
    let shared = RectF {
        left: slot_right,
        top: panel.top,
        right: discard_left,
        bottom: panel.bottom,
    };
    let swap = RectF {
        left: discard_left,
        top: panel.top,
        right: stop_left,
        bottom: panel.bottom,
    };
    let button = RectF {
        left: stop_left,
        top: panel.top,
        right: panel.right,
        bottom: panel.bottom,
    };

    let view = RecordBarView {
        bar: to,
        state,
        since_ms: 0,
        changed: false,
        word_from: 0.0,
        dark,
        accent,
        surface: Surface::Solid,
        focus: None,
        motion: &Motion::SETTLED,
        animate: false,
        handover: None,
        mic_level: 0.0,
        dot_layer: false,
    };
    let from_look = Insides {
        dark,
        accent,
        focus: None,
        motion: &Motion::SETTLED,
        glyph_fade: None,
        mark_reach: None,
    };

    // 1. Shared switches, dividers and disabled Pause stay at 100% opacity anchored to right.
    p.clip(shared, |p| {
        p.translate(to_dx, to_dy, |p| paint_insides(p, &view));
    });

    // 2. Front slot: outgoing zone dimensions and incoming 0:00 clock track the morphing left edge.
    p.clip(front, |p| {
        if out_alpha > 0.0
            && let Some(zone_rect) = zone_slot
        {
            p.translate(from_left_dx, from_dy, |p| {
                p.clip(zone_rect, |p| {
                    if out_alpha >= 1.0 {
                        paint_bar_insides(p, from, &from_look);
                    } else {
                        p.opacity_within(zone_rect, out_alpha, |p| {
                            paint_bar_insides(p, from, &from_look);
                        });
                    }
                });
            });
        }
        if in_alpha > 0.0 {
            p.translate(to_left_dx, to_dy, |p| {
                if in_alpha >= 1.0 {
                    paint_time(p, &view, slot, 1.0);
                } else {
                    p.opacity_within(slot, in_alpha, |p| {
                        paint_time(p, &view, slot, 1.0);
                    });
                }
            });
        }
    });

    // 3. Close -> Discard button cell cross-fades cleanly in place.
    p.clip(swap, |p| {
        if out_alpha > 0.0 {
            if out_alpha >= 1.0 {
                p.translate(from_dx, from_dy, |p| paint_bar_insides(p, from, &from_look));
            } else {
                p.opacity_within(swap, out_alpha, |p| {
                    p.translate(from_dx, from_dy, |p| paint_bar_insides(p, from, &from_look));
                });
            }
        }
        if in_alpha > 0.0 {
            if in_alpha >= 1.0 {
                p.translate(to_dx, to_dy, |p| paint_insides(p, &view));
            } else {
                p.opacity_within(swap, in_alpha, |p| {
                    p.translate(to_dx, to_dy, |p| paint_insides(p, &view));
                });
            }
        }
    });

    // 4. Start -> Stop: keep the accent pill fill at 100% opacity, cross-fading glyph & label only.
    let scale = to.scale_percent;
    let stop_shifted = RectF {
        left: stop.left + to_dx,
        top: stop.top + to_dy,
        right: stop.right + to_dx,
        bottom: stop.bottom + to_dy,
    };
    let fill = labelled_fill(stop_shifted, scale);
    p.clip(button, |p| {
        let ink =
            paint_accent_button_from(p, fill, None, ControlState::Normal, accent, dark, scale);
        if out_alpha > 0.0 {
            if out_alpha >= 1.0 {
                paint_labelled_insides(p, fill, start_ctrl.icon, START_LABEL, ink, scale);
            } else {
                p.opacity_within(button, out_alpha, |p| {
                    paint_labelled_insides(p, fill, start_ctrl.icon, START_LABEL, ink, scale);
                });
            }
        }
        if in_alpha > 0.0 {
            if in_alpha >= 1.0 {
                paint_labelled_insides(p, fill, stop_ctrl.icon, STOP_LABEL, ink, scale);
            } else {
                p.opacity_within(button, in_alpha, |p| {
                    paint_labelled_insides(p, fill, stop_ctrl.icon, STOP_LABEL, ink, scale);
                });
            }
        }
    });

    true
}

/// The record bar of `view` over its surface: its buttons and the time slot.
fn paint_insides(p: &mut Painter<'_>, view: &RecordBarView<'_>) {
    let bar = view.bar;
    let change = change_share(view);
    let glyph_fade: Option<GlyphFade> = (change < 1.0).then(|| {
        let old = if view.state.paused {
            PAUSE_GLYPH
        } else {
            PLAY_GLYPH
        };
        (ControlId::RecPause, old, change)
    });
    paint_bar_insides(p, bar, &insides(view, glyph_fade));
    if let Some(slot) = time_slot(bar) {
        paint_time(p, view, slot, change);
    }
}

/// The record bar of `view` while it takes over from the Start bar `h`: the cells they
/// share (the switches, the dividers, Pause greyed) as they are; the front slot and Close
/// into Discard cross-faded; Start into Stop with its accent fill kept, only its glyph and
/// label cross-faded. While the slot's width glides, the Start bar's slot goes with the
/// slot's left edge, as the record bar's does.
fn paint_handover(p: &mut Painter<'_>, view: &RecordBarView<'_>, h: &Handover<'_>) {
    let bar = view.bar;
    let r = RectF::from(bar.rect);
    let cell = |id: ControlId| {
        bar.controls
            .iter()
            .find(|c| c.id == id)
            .map(|c| RectF::from(c.rect))
    };
    let (Some(slot), Some(discard), Some(stop)) = (
        cell(ControlId::RecTime),
        cell(ControlId::RecDiscard),
        cell(ControlId::RecStop),
    ) else {
        paint_insides(p, view);
        return;
    };
    let front = RectF {
        right: slot.right,
        ..r
    };
    let shared = RectF {
        left: slot.right,
        right: discard.left,
        ..r
    };
    let swap = RectF {
        left: discard.left,
        right: stop.left,
        ..r
    };
    let button = RectF {
        left: stop.left,
        ..r
    };
    // The Start bar with its front slot's left edge on this bar's.
    let start_slot = h
        .start
        .controls
        .iter()
        .find(|c| matches!(c.id, ControlId::RecZoneSize(_)))
        .map(|c| c.rect.left);
    let slot_left = bar
        .controls
        .iter()
        .find(|c| c.id == ControlId::RecTime)
        .map(|c| c.rect.left);
    let shifted = match (start_slot, slot_left) {
        (Some(from), Some(to)) if from != to => Some(h.start.translate(to - from, 0)),
        _ => None,
    };
    let start_front = shifted.as_ref().unwrap_or(h.start);
    let look = Insides {
        dark: view.dark,
        accent: view.accent,
        focus: None,
        motion: &Motion::SETTLED,
        glyph_fade: None,
        mark_reach: None,
    };
    let start = |which: &Bar, p: &mut Painter<'_>| paint_bar_insides(p, which, &look);
    if h.share <= 0.0 {
        // The very start, without layers: to the pixel the Start bar.
        p.clip(shared, |p| paint_insides(p, view));
        let changed = RectF {
            left: discard.left,
            ..r
        };
        p.clip(front, |p| start(start_front, p));
        p.clip(changed, |p| start(h.start, p));
        return;
    }
    p.clip(shared, |p| paint_insides(p, view));
    for (part, from) in [(front, start_front), (swap, h.start)] {
        p.clip(part, |p| {
            p.opacity_within(part, 1.0 - h.share, |p| start(from, p));
            p.opacity_within(part, h.share, |p| paint_insides(p, view));
        });
    }
    // Start and Stop are one accent button: its fill stays, its glyph and label
    // cross-fade.
    let Some(c) = bar.controls.iter().find(|c| c.id == ControlId::RecStop) else {
        return;
    };
    let scale = bar.scale_percent;
    let from = view.motion.blend(c.id).map(|b| (b.from, b.t));
    let state = shown_state(bar, c);
    let start_icon = h
        .start
        .controls
        .iter()
        .find(|c| c.id == ControlId::RecStart)
        .map_or(c.icon, |s| s.icon);
    let fill = labelled_fill(stop, scale);
    p.clip(button, |p| {
        let ink = paint_accent_button_from(p, fill, from, state, view.accent, view.dark, scale);
        p.opacity_within(button, 1.0 - h.share, |p| {
            paint_labelled_insides(p, fill, start_icon, START_LABEL, ink, scale);
        });
        p.opacity_within(button, h.share, |p| {
            paint_labelled_insides(p, fill, c.icon, STOP_LABEL, ink, scale);
        });
    });
}

/// Repaints only the time slot of `view` (the [`ControlId::RecTime`] rectangle, wholly
/// inside the bar): the surface under it, the mark and the time. Nothing outside the slot
/// changes, and nothing is allocated: for the dot's pulse and the clock between whole
/// repaints ([`paint_record_bar`]).
pub fn paint_time_slot(p: &mut Painter<'_>, view: &RecordBarView<'_>) {
    let Some(slot) = time_slot(view.bar) else {
        return;
    };
    p.clip(slot, |p| {
        // The window's content is see-through where the material shows: start clear.
        p.clear([0, 0, 0, 0]);
        surface(p, view);
        paint_time(p, view, slot, change_share(view));
    });
}

/// How the buttons of `view` are painted: its theme, focus and blends, `glyph_fade`, and
/// the microphone's mark reaching out with its level.
fn insides<'v>(view: &RecordBarView<'v>, glyph_fade: Option<GlyphFade>) -> Insides<'v> {
    Insides {
        dark: view.dark,
        accent: view.accent,
        focus: view.focus,
        motion: view.motion,
        glyph_fade,
        mark_reach: (view.mic_level > 0.0).then_some((ControlId::RecMicrophone, view.mic_level)),
    }
}

/// Repaints only the microphone switch of `view` (its rectangle, wholly inside the bar):
/// the surface under it and the switch with its mark at `view.mic_level`. Nothing outside
/// it changes, and nothing is allocated: for the level line between whole repaints
/// ([`paint_record_bar`]), as often as [`MicMeter::repaint_ms`] says.
pub fn paint_mic_cell(p: &mut Painter<'_>, view: &RecordBarView<'_>) {
    let Some(cell) = mic_cell(view.bar) else {
        return;
    };
    p.clip(cell, |p| {
        p.clear([0, 0, 0, 0]);
        surface(p, view);
        paint_bar_button(p, view.bar, ControlId::RecMicrophone, &insides(view, None));
    });
}

/// The microphone switch's rectangle in `bar`.
pub fn mic_cell(bar: &Bar) -> Option<RectF> {
    bar.controls
        .iter()
        .find(|c| c.id == ControlId::RecMicrophone)
        .map(|c| RectF::from(c.rect))
}

/// How loud a peak of `peak` (a sample's absolute value, 0.0 to 1.0) reads on the
/// microphone's level line, 0.0 to 1.0: on a decibel scale from [`METER_FLOOR_DB`] (and
/// quieter) to 0 dBFS, so speech moves it well clear of both ends.
pub fn mic_share(peak: f32) -> f32 {
    if peak.is_nan() || peak <= 0.0 {
        return 0.0;
    }
    let db = 20.0 * peak.log10();
    ((db - METER_FLOOR_DB) / -METER_FLOOR_DB).clamp(0.0, 1.0)
}

/// The level line's next value from `level` towards `target` after `dt_ms`: up fast
/// ([`METER_ATTACK_MS`]), down slowly ([`METER_RELEASE_MS`]); at `target` at once with
/// Windows' "Animation effects" off (`animate` false), the level being information.
pub fn meter_follow(level: f32, target: f32, dt_ms: f32, animate: bool) -> f32 {
    if !animate {
        return target;
    }
    let tau = if target > level {
        METER_ATTACK_MS
    } else {
        METER_RELEASE_MS
    };
    let k = 1.0 - (-dt_ms.max(0.0) / tau).exp();
    level + (target - level) * k
}

/// The microphone's level line over time: the mark under the switched-on microphone
/// widens with the level while the recording runs. It comes and goes (the microphone
/// switched, a pause or resume) over the pause glyph's [`STATE_FADE_MS`], on the same
/// easing, and needs no frames once gone.
#[derive(Debug, Clone, Copy, Default)]
pub struct MicMeter {
    /// The level shown, 0.0 to 1.0, smoothed ([`meter_follow`]).
    level: f32,
    /// The line shows (or is coming in).
    on: bool,
    /// When `on` last turned, and how present the line was then.
    turned: Option<(Instant, f32)>,
    /// When `level` was last brought up to date.
    at: Option<Instant>,
}

impl MicMeter {
    /// How present the line is at `now`, 0.0 to 1.0.
    fn presence(&self, now: Instant, animate: bool) -> f32 {
        let to = if self.on { 1.0 } else { 0.0 };
        match self.turned {
            Some((t, from)) if animate => {
                let ms = now.saturating_duration_since(t).as_secs_f32() * 1_000.0;
                from + (to - from) * decelerate(ms / STATE_FADE_MS)
            }
            _ => to,
        }
    }

    /// At `now` the line should show (`on`: the microphone on, the recording running) and
    /// the microphone's latest peak is `peak` ([`mic_share`]).
    pub fn update(&mut self, on: bool, peak: f32, now: Instant, animate: bool) {
        if on != self.on {
            let from = self.presence(now, animate);
            self.on = on;
            self.turned = Some((now, from));
        }
        let target = if on { mic_share(peak) } else { 0.0 };
        let dt = self.at.map_or(0.0, |t| {
            now.saturating_duration_since(t).as_secs_f32() * 1_000.0
        });
        self.level = meter_follow(self.level, target, dt, animate);
        self.at = Some(now);
        if !on && self.presence(now, animate) <= 0.0 {
            self.level = 0.0;
        }
    }

    /// How far the mark reaches out at `now` ([`RecordBarView::mic_level`]).
    pub fn reach(&self, now: Instant, animate: bool) -> f32 {
        self.level * self.presence(now, animate)
    }

    /// In how many milliseconds the line needs its next frame: the display's next
    /// ([`NEXT_FRAME_MS`]) while it comes or goes, the dot's pulse rate while it shows;
    /// `None` once gone.
    pub fn repaint_ms(&self, now: Instant, animate: bool) -> Option<u64> {
        let p = self.presence(now, animate);
        if self.on && p >= 1.0 {
            Some(PULSE_FRAME_MS)
        } else if self.on || p > 0.0 {
            Some(NEXT_FRAME_MS)
        } else {
            None
        }
    }
}

/// In how many milliseconds the time slot of `view` next looks different: the display's
/// next frame during a cross-fade ([`NEXT_FRAME_MS`]), the next frame of the dot's pulse
/// ([`PULSE_FRAME_MS`]) unless the dot has a layer of its own that pulses it
/// ([`RecordBarView::dot_layer`]), or the next second of the clock or of "Paused" taking
/// turns with it.
pub fn time_slot_repaint_ms(view: &RecordBarView<'_>) -> u64 {
    if view.handover.is_some_and(|h| h.share < 1.0) {
        return NEXT_FRAME_MS;
    }
    if view.changed && view.animate && (view.since_ms as f32) < STATE_FADE_MS {
        return NEXT_FRAME_MS;
    }
    if view.state.paused {
        let at = view.since_ms % (2 * PAUSED_TURN_MS);
        let into_turn = at % PAUSED_TURN_MS;
        if view.animate && (into_turn as f32) < PAUSED_FADE_MS {
            return NEXT_FRAME_MS;
        }
        return PAUSED_TURN_MS - into_turn;
    }
    if view.animate && !view.dot_layer {
        return PULSE_FRAME_MS;
    }
    1_000 - view.state.elapsed_ms % 1_000
}

/// The recording dot of `view` as a layer of its own shows it ([`crate::Target::show_dot`]):
/// where it is, its colours, and how opaque, pulsing from `pulse_from` (the moment
/// `view.since_ms` counts from) while the recording runs with "Animation effects" on, held
/// otherwise; as [`paint_record_bar`] paints it. `None` when no dot shows (paused, or the
/// Start bar still being taken over).
pub fn record_dot(view: &RecordBarView<'_>, pulse_from: Instant) -> Option<Dot> {
    if view.handover.is_some_and(|h| h.share < 1.0) {
        return None;
    }
    let slot = time_slot(view.bar)?;
    let change = change_share(view);
    let paused = view.state.paused;
    let dot = if paused { 1.0 - change } else { change };
    if dot <= 0.0 {
        return None;
    }
    let pulsing = view.animate && !paused;
    let opacity = if pulsing && dot >= 1.0 {
        DotOpacity::Pulse {
            since: pulse_from,
            period: Duration::from_millis(table::PULSE_MS),
            low: PULSE_LOW,
        }
    } else if pulsing {
        DotOpacity::Held(dot * pulse_at(view.since_ms))
    } else {
        DotOpacity::Held(dot)
    };
    let t = theme(view.dark);
    let px = |dip: f32| dip_to_px(dip, view.bar.scale_percent) as f32;
    let mark = slot_mark_rect(slot, view.bar.scale_percent);
    Some(Dot {
        centre: dot_centre(slot, mark),
        radius: px(DOT_DIP / 2.0),
        colour: t.critical,
        halo_radius: px(DOT_DIP / 2.0 + HALO_DIP),
        halo_colour: fade(t.critical, HALO_ALPHA),
        opacity,
    })
}

/// The dot's pulse `since_ms` into it, 1.0 to [`PULSE_LOW`] and back.
fn pulse_at(since_ms: u64) -> f32 {
    pulse_opacity(
        Duration::from_millis(since_ms),
        Duration::from_millis(table::PULSE_MS),
        PULSE_LOW,
    )
}

/// Where the dot's centre is in the time `slot` with its mark's column `mark`.
fn dot_centre(slot: RectF, mark: RectF) -> snip_geometry::PointF {
    snip_geometry::PointF {
        x: (mark.left + mark.right) / 2.0,
        y: ((slot.top + slot.bottom) / 2.0).round(),
    }
}

/// The time slot's rectangle in `bar`.
fn time_slot(bar: &Bar) -> Option<RectF> {
    bar.controls
        .iter()
        .find(|c| c.id == ControlId::RecTime)
        .map(|c| RectF::from(c.rect))
}

/// How far the last pause or resume has got: 1.0 once over, or when there was none.
fn change_share(view: &RecordBarView<'_>) -> f32 {
    if view.changed && view.animate {
        decelerate(view.since_ms as f32 / STATE_FADE_MS)
    } else {
        1.0
    }
}

/// The bar's surface: acrylic layers over Windows' material ([`Surface::System`]), nothing
/// over its flat colour, or an opaque panel with its edge ([`Surface::Solid`]).
fn surface(p: &mut Painter<'_>, view: &RecordBarView<'_>) {
    let t = theme(view.dark);
    let px = |dip: f32| dip_to_px(dip, view.bar.scale_percent) as f32;
    let r = RectF::from(view.bar.rect);
    let radius = px(BAR_RADIUS_DIP);
    if super::paint::contrast_surface(p, r, radius, view.bar.scale_percent) {
        return;
    }
    match view.surface {
        Surface::System => acrylic_layers(p, r, radius, view.dark),
        Surface::SystemFlat => {}
        Surface::Solid => {
            p.fill_round_rect(r, radius, t.solid);
            let w = px(1.0).max(1.0);
            p.stroke_round_rect(r.grow(-w / 2.0), radius - w / 2.0, w, t.stroke);
        }
    }
}

/// "Paused"'s share of the time slot `since_ms` after a pause (0.0 the time, 1.0 the word):
/// they take turns each second, cross-fading over [`PAUSED_FADE_MS`].
pub fn paused_word_share(since_ms: u64, animate: bool) -> f32 {
    let at = since_ms % (2 * PAUSED_TURN_MS);
    let fading = |ms: u64| {
        if animate {
            (ms as f32 / PAUSED_FADE_MS).min(1.0)
        } else {
            1.0
        }
    };
    if at < PAUSED_TURN_MS {
        fading(at)
    } else {
        1.0 - fading(at - PAUSED_TURN_MS)
    }
}

/// The time slot of `view` in `slot`: the mark (the pulsing dot, or the amber pause mark)
/// and the time, or "Paused" in turns with it; `change` is how far the last pause or
/// resume has got.
fn paint_time(p: &mut Painter<'_>, view: &RecordBarView<'_>, slot: RectF, change: f32) {
    let t = theme(view.dark);
    let px = |dip: f32| dip_to_px(dip, view.bar.scale_percent) as f32;
    let paused = view.state.paused;
    let mark = slot_mark_rect(slot, view.bar.scale_percent);
    let (dot, pause_mark) = if paused {
        (1.0 - change, change)
    } else {
        (change, 1.0 - change)
    };
    // With a layer of its own ([`record_dot`]) the dot is not painted here.
    if dot > 0.0 && !view.dot_layer {
        let pulse = if view.animate && !paused {
            pulse_at(view.since_ms)
        } else {
            1.0
        };
        let centre = dot_centre(slot, mark);
        let a = dot * pulse;
        let halo = px(DOT_DIP / 2.0 + HALO_DIP);
        p.fill_ellipse(centre, halo, halo, fade(t.critical, a * HALO_ALPHA));
        let d = px(DOT_DIP / 2.0);
        p.fill_ellipse(centre, d, d, fade(t.critical, a));
    }
    if pause_mark > 0.0 {
        let style = TextStyle {
            family: ICON_FONT,
            size: px(MARK_DIP),
            weight: 400,
            align: TextAlign::Center,
        };
        glyph(p, PAUSED_MARK, mark, &style, fade(t.caution, pause_mark));
    }

    // The word's share: 0 shows the time, 1 "Paused"; in turns of a second while paused,
    // and fading out with the resume's cross-fade from where it was.
    let word = if paused {
        paused_word_share(view.since_ms, view.animate)
    } else {
        view.word_from * (1.0 - change)
    };
    let scale = view.bar.scale_percent;
    let (style, text) = (slot_text_style(scale), slot_text_rect(slot, scale));
    // Recording: the primary text colour; paused: the tertiary, greyed, both words. The
    // change blends them.
    let colour = {
        let dimmed = if t.contrast.is_some() {
            t.icon_disabled
        } else if view.dark {
            PAUSED_TEXT_DARK
        } else {
            PAUSED_TEXT_LIGHT
        };
        let (a, b) = if paused {
            (t.icon, dimmed)
        } else {
            (dimmed, t.icon)
        };
        if change >= 1.0 {
            b
        } else {
            blend(a, b, change)
        }
    };
    if word < 1.0 {
        let time = ElapsedText::of(view.state.elapsed_ms);
        p.text_passing(time.as_str(), text, &style, fade(colour, 1.0 - word));
    }
    if word > 0.0 {
        p.text(PAUSED_TEXT, text, &style, fade(colour, word));
    }
}

/// The Start bar's front slot `slot` (its [`ControlId::RecZoneSize`] rectangle) at
/// `scale_percent` in theme `t`: the zone glyph in the mark's column and `size` as
/// "1280 × 720", in the time's style.
pub(crate) fn paint_zone_size(
    p: &mut Painter<'_>,
    slot: RectF,
    scale_percent: u32,
    size: Size,
    t: &Theme,
) {
    let style = TextStyle {
        family: ICON_FONT,
        size: dip_to_px(MARK_DIP, scale_percent) as f32,
        weight: 400,
        align: TextAlign::Center,
    };
    let mark = slot_mark_rect(slot, scale_percent);
    glyph(p, ZONE_GLYPH, mark, &style, t.icon_secondary);
    let text = size_text(size);
    let (style, rect) = (
        slot_text_style(scale_percent),
        slot_text_rect(slot, scale_percent),
    );
    p.text(&text, rect, &style, t.icon);
}

/// The non-interactive red-dot "Record" badge shown on the capture bar when Win+Shift+R
/// opens instant-record mode in combined capture mode.
pub(crate) fn paint_instant_record_badge(
    p: &mut Painter<'_>,
    slot: RectF,
    scale_percent: u32,
    t: &Theme,
) {
    let px = |dip: f32| dip_to_px(dip, scale_percent) as f32;
    let mark = slot_mark_rect(slot, scale_percent);
    let centre = snip_geometry::PointF {
        x: (mark.left + mark.right) / 2.0,
        y: ((slot.top + slot.bottom) / 2.0).round(),
    };
    let halo = px(DOT_DIP / 2.0 + HALO_DIP);
    p.fill_ellipse(centre, halo, halo, fade(t.critical, HALO_ALPHA));
    let d = px(DOT_DIP / 2.0);
    p.fill_ellipse(centre, d, d, t.critical);
    let (style, rect) = (
        slot_text_style(scale_percent),
        slot_text_rect(slot, scale_percent),
    );
    p.text(super::capture_bar::RECORD_LABEL, rect, &style, t.icon);
}

/// The column of the front slot's mark (the dot, the pause mark, the zone glyph).
fn slot_mark_rect(slot: RectF, scale_percent: u32) -> RectF {
    let px = |dip: f32| dip_to_px(dip, scale_percent) as f32;
    RectF {
        left: slot.left + px(MARK_LEFT_DIP),
        right: slot.left + px(MARK_LEFT_DIP + MARK_DIP),
        ..slot
    }
}

/// The front slot's text style: the time's, the zone's size's.
fn slot_text_style(scale_percent: u32) -> TextStyle {
    TextStyle {
        family: UI_FONT,
        size: dip_to_px(TIME_TEXT_DIP, scale_percent) as f32,
        weight: 600,
        align: TextAlign::Start,
    }
}

/// Where the front slot's text goes, raised as a menu label is.
fn slot_text_rect(slot: RectF, scale_percent: u32) -> RectF {
    let px = |dip: f32| dip_to_px(dip, scale_percent) as f32;
    let raise = px(TEXT_RAISE_DIP);
    RectF {
        left: slot.left + px(TEXT_LEFT_DIP),
        top: slot.top - raise,
        bottom: slot.bottom - raise,
        ..slot
    }
}

/// `a` turning into `b` at `k` (0.0 to 1.0), channel by channel.
fn blend(a: [u8; 4], b: [u8; 4], k: f32) -> [u8; 4] {
    let k = k.clamp(0.0, 1.0);
    std::array::from_fn(|i| {
        let (x, y) = (f32::from(a[i]), f32::from(b[i]));
        (x + (y - x) * k).round() as u8
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_border_halves_while_paused() {
        assert_eq!(border_opacity(false, None, true), 1.0);
        assert_eq!(border_opacity(true, Some(250), true), 0.5);
        assert_eq!(border_opacity(true, Some(0), true), 1.0);
        assert_eq!(border_opacity(true, Some(0), false), 0.5);
        let mid = border_opacity(false, Some(100), true);
        assert!(mid > 0.5 && mid < 1.0, "{mid}");
    }

    /// The level line reads peaks in decibels from -50 dBFS, follows a louder peak fast
    /// and a quieter one slowly, and without Windows' animations jumps to the level.
    #[test]
    fn the_level_line_reads_decibels_up_fast_and_down_slowly() {
        let near = |a: f32, b: f32| (a - b).abs() < 1e-3;
        assert_eq!(mic_share(0.0), 0.0);
        assert_eq!(mic_share(0.001), 0.0);
        assert!(near(mic_share(0.1), 0.6), "-20 dBFS");
        assert_eq!(mic_share(1.0), 1.0);
        // After 40 ms up, 63 % of the way; after 40 ms down, under 13 %.
        assert!(near(
            meter_follow(0.0, 1.0, 40.0, true),
            1.0 - (-1.0f32).exp()
        ));
        let down = 1.0 - meter_follow(1.0, 0.0, 40.0, true);
        assert!(down > 0.1 && down < 0.13, "{down}");
        assert_eq!(meter_follow(1.0, 0.2, 40.0, false), 0.2);
    }

    /// The line comes in over the pause glyph's fade, shows the level, goes over the same
    /// fade at a pause and then needs no more frames; at once without animations.
    #[test]
    fn the_level_line_comes_and_goes_with_the_state_fade() {
        let t0 = Instant::now();
        let ms = |n: u64| t0 + std::time::Duration::from_millis(n);
        let mut m = MicMeter::default();
        assert_eq!(m.repaint_ms(t0, true), None);
        m.update(true, 1.0, t0, true);
        assert_eq!(m.reach(t0, true), 0.0);
        assert_eq!(m.repaint_ms(t0, true), Some(NEXT_FRAME_MS));
        m.update(true, 1.0, ms(200), true);
        assert!(m.reach(ms(200), true) > 0.9);
        assert_eq!(m.repaint_ms(ms(200), true), Some(PULSE_FRAME_MS));
        m.update(false, 1.0, ms(300), true);
        assert!(m.reach(ms(340), true) < m.reach(ms(300), true));
        assert_eq!(m.repaint_ms(ms(340), true), Some(NEXT_FRAME_MS));
        m.update(false, 0.0, ms(400), true);
        assert_eq!(m.reach(ms(400), true), 0.0);
        assert_eq!(m.repaint_ms(ms(400), true), None);

        let mut still = MicMeter::default();
        still.update(true, 0.1, t0, false);
        assert!((still.reach(t0, false) - 0.6).abs() < 1e-3);
        still.update(false, 0.1, ms(33), false);
        assert_eq!(still.reach(ms(33), false), 0.0);
        assert_eq!(still.repaint_ms(ms(33), false), None);
    }
}
