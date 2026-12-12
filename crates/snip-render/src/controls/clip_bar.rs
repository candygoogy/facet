//! The clip window's bar, on the
//! window's Mica under the timeline: Play, the time, Volume; at the right Trim and Create
//! GIF with their labels, then Copy, Save as and the folder as icons, and Delete apart at
//! the end; a temporary clip (auto-save off) has no folder and no Delete. In trim mode,
//! Cancel and Apply take the right side. And the volume flyout over the Volume button.
//!
//! Buttons are the bars' (a 44-DIP row, 36-DIP icon buttons);
//! Cancel and Apply are WinUI buttons as the corner card's. Layout is pure.

use snip_geometry::{Mode, Rect, RectF, dip_to_px};

use super::content_dialog::DialogContent;
use super::flyout::{Behind, slider_parts, thumb_centre_px};
use super::layout::Metrics;
use super::menu::Menu;
use super::motion::{FLYOUT_SLIDE_DIP, Motion};
use super::paint::{button_look, fade, focus_ring_around, glyph, paint_slider, panel, theme};
use super::preview::paint_push_button_blended;
use super::record_bar::ElapsedText;
use super::slider::Slider;
use super::{Bar, Control, ControlId, ControlState};
use crate::painter::{Backdrop, ICON_FONT, Painter, TextAlign, TextStyle, UI_FONT, Under};

/// The clip bar's height (the window gives it this much), an icon button's side, the
/// space between buttons, in DIPs.
pub const CLIP_ROW_DIP: f32 = 44.0;
const ICON_BUTTON_DIP: f32 = 36.0;
const GAP_DIP: f32 = 2.0;
/// A labelled button: side padding, icon, space between icon and label, in DIPs.
const LABELLED_PAD_DIP: f32 = 11.0;
const LABELLED_ICON_DIP: f32 = 16.0;
const LABELLED_GAP_DIP: f32 = 8.0;
/// The labels' widths at 14 DIPs in Segoe UI Variable Text, measured, in DIPs.
const TRIM_LABEL_DIP: f32 = 27.0;
const GIF_LABEL_DIP: f32 = 65.0;
/// Cancel and Apply: width, height and the space between them, in DIPs.
const PUSH_DIP: (f32, f32) = (96.0, 32.0);
const PUSH_GAP_DIP: f32 = 8.0;
/// The time: text size, space before and after it, in DIPs.
const TIME_TEXT_DIP: f32 = 13.0;
const TIME_BEFORE_DIP: f32 = 6.0;
const TIME_AFTER_DIP: f32 = 8.0;
/// Trim mode's "Keeps …" readout ends this far before Cancel, in DIPs.
const KEPT_GAP_DIP: f32 = 14.0;
/// The dividers (between Create GIF and Copy, and before Delete): their height, in DIPs.
const DIVIDER_HEIGHT_DIP: f32 = 24.0;
/// Corners of a button, in DIPs (ControlCornerRadius).
const BUTTON_RADIUS_DIP: f32 = 4.0;
/// Size of a button's icon, in DIPs.
const ICON_DIP: f32 = 16.0;

/// Segoe Fluent Icons: PlaySolid, PauseSolid, Volume, Mute, Trim, GIF, Copy, SaveAs,
/// FolderOpen, Delete.
const PLAY: char = '\u{F5B0}';
const PAUSE: char = '\u{F8AE}';
const VOLUME: char = '\u{E767}';
const MUTE: char = '\u{E74F}';

/// The tooltip (for the GIF panel's and the dialog's controls, none: their labels show)
/// and icon of a clip window control, as in Snipping Tool.
pub(crate) fn clip_face(id: ControlId) -> (&'static str, char) {
    match id {
        ControlId::ClipPlay => ("Play", PLAY),
        ControlId::ClipMute => ("Mute (M)", VOLUME),
        ControlId::ClipVolume => ("Volume", VOLUME),
        ControlId::ClipTrim => ("Video trim (Ctrl + E)", '\u{E78A}'),
        ControlId::ClipGif => ("Create GIF (Ctrl + G)", '\u{F4A9}'),
        ControlId::ClipCopy => ("Copy (Ctrl + C)", '\u{E8C8}'),
        ControlId::ClipSaveAs => ("Save as (Ctrl + S)", '\u{E792}'),
        ControlId::ClipFolder => ("Open screen recordings folder", '\u{E838}'),
        // Delete, the record bar's Discard glyph.
        ControlId::ClipDelete => ("Delete (Del)", '\u{E74D}'),
        ControlId::TrimApply => ("Apply (Enter)", '\u{0}'),
        ControlId::TrimCancel => ("Cancel (Esc)", '\u{0}'),
        ControlId::TrimStart => ("Start trim handle", '\u{0}'),
        ControlId::TrimEnd => ("End trim handle", '\u{0}'),
        // The timeline's tooltip is the time under the pointer, the window's.
        ControlId::ClipTimeline => ("", '\u{0}'),
        _ => ("", '\u{0}'),
    }
}

/// The label a clip window control shows on it: Trim, Create GIF, Cancel, Apply, and the
/// GIF panel's and the too-long dialog's. Empty for icon buttons.
pub fn clip_label(id: ControlId) -> &'static str {
    match id {
        ControlId::ClipTrim => "Trim",
        ControlId::ClipGif => "Create GIF",
        ControlId::TrimApply => "Apply",
        ControlId::TrimCancel | ControlId::GifCancel => "Cancel",
        ControlId::GifHigh => "High",
        ControlId::GifLow => "Low",
        ControlId::GifWidth(480) => "480 px",
        ControlId::GifWidth(640) => "640 px",
        ControlId::GifWidth(800) => "800 px",
        ControlId::GifCopy => "Copy",
        ControlId::GifExport => "Export",
        ControlId::GifContinue => "Continue",
        _ => "",
    }
}

/// A control of `id` with its face.
pub(crate) fn clip_control(id: ControlId, state: ControlState) -> Control {
    let (tooltip, icon) = clip_face(id);
    Control {
        id,
        rect: Rect::default(),
        state,
        tooltip,
        icon,
        copied: false,
    }
}

/// A bar of `controls` in `rect`, with no menu.
pub(crate) fn plain_bar(rect: Rect, controls: Vec<Control>, scale_percent: u32) -> Bar {
    Bar {
        rect,
        controls,
        scale_percent,
        mode: Mode::Rectangle,
        menu: Menu::none(),
        menu_aside: None,
        ink: Vec::new(),
    }
}

/// What the clip bar shows.
#[derive(Debug, Clone, PartialEq)]
pub struct ClipBarState {
    /// The clip plays: Play becomes Pause.
    pub playing: bool,
    /// The sound is off.
    pub muted: bool,
    /// The volume, 0.0 to 1.0.
    pub volume: f32,
    /// Where the playhead is, in milliseconds.
    pub position_ms: u64,
    /// The clip's length, in milliseconds.
    pub duration_ms: u64,
    /// Trim mode: Cancel and Apply instead of the clip's buttons.
    pub trimming: bool,
    /// Work going on ("Trimming 40%"), shown in place of the time; in trim mode Apply is
    /// disabled meanwhile.
    pub busy: Option<String>,
    /// In trim mode, the kept part's length in milliseconds: "Keeps 0:19.333 · 1160
    /// frames" before Cancel.
    pub kept_ms: u64,
    /// In trim mode, the kept part's length in frames.
    pub kept_frames: u64,
    /// The clip is a temporary copy (auto-save off): it was never saved, so the bar has no
    /// folder to open and nothing to delete, and ends with Save as.
    pub temporary: bool,
}

/// `ms` to the millisecond, as trim mode shows a time: "0:07.567", "1:02:03.075".
pub fn format_exact(ms: u64) -> String {
    ElapsedText::exact(ms).as_str().to_owned()
}

/// Trim mode's readout before Cancel in its three parts: "Keeps ", the kept length (the
/// strong part) and " · 1160 frames" ("1 frame" for one).
fn kept_parts(state: &ClipBarState) -> [ElapsedText; 3] {
    let mut lead = ElapsedText::default();
    lead.append("Keeps ");
    let mut tail = ElapsedText::default();
    tail.append(" \u{b7} ");
    tail.number(state.kept_frames, 1);
    tail.append(if state.kept_frames == 1 {
        " frame"
    } else {
        " frames"
    });
    [lead, ElapsedText::exact(state.kept_ms), tail]
}

/// The two parts of the time: where the playhead is, and " / " with the length. In trim
/// mode, where the playhead is to the millisecond, alone.
fn time_parts(state: &ClipBarState) -> (ElapsedText, ElapsedText) {
    if state.trimming {
        return (
            ElapsedText::exact(state.position_ms),
            ElapsedText::default(),
        );
    }
    (
        ElapsedText::of(state.position_ms),
        ElapsedText::prefixed(" / ", state.duration_ms),
    )
}

/// A generous width for `text` at the time's size, in DIPs, from its characters: the
/// time's place is kept while it counts, so nothing after it moves.
fn time_width_dip(text: &str) -> f32 {
    text.chars()
        .map(|c| match c {
            '0'..='9' => 7.4,
            ':' | ' ' | '.' => 3.8,
            '/' => 5.4,
            '%' => 10.6,
            _ => 7.6,
        })
        .sum()
}

/// The width the time keeps for the whole clip, in DIPs: the length's text twice, or the
/// busy text when longer.
fn time_room_dip(state: &ClipBarState) -> f32 {
    let longest = format!(
        "{0} / {0}",
        super::record_bar::format_elapsed(state.duration_ms.max(state.position_ms))
    );
    let busy = state.busy.as_deref().map_or(0.0, time_width_dip);
    time_width_dip(&longest).max(busy)
}

/// The clip bar across `area` (the row under the timeline) at `scale_percent` for
/// `state`: buttons centred down the row, Play at its left edge, the last button at its
/// right edge. The bar's rectangle is `area`; it has no panel.
pub fn clip_bar(area: Rect, scale_percent: u32, state: &ClipBarState) -> Bar {
    let px = |dip: f32| dip_to_px(dip, scale_percent);
    let mid = (area.top + area.bottom) / 2;
    let at = |id: ControlId, state: ControlState, left: i32, w: i32, h: i32| {
        let mut c = clip_control(id, state);
        c.rect = Rect {
            left,
            top: mid - h / 2,
            right: left + w,
            bottom: mid - h / 2 + h,
        };
        c
    };
    let icon = px(ICON_BUTTON_DIP);
    let gap = px(GAP_DIP);
    let mut controls = Vec::new();

    let mut play = at(
        ControlId::ClipPlay,
        ControlState::Normal,
        area.left,
        icon,
        icon,
    );
    if state.playing {
        play.tooltip = "Pause";
        play.icon = PAUSE;
    }
    let time_right = play.rect.right + px(TIME_BEFORE_DIP + time_room_dip(state) + TIME_AFTER_DIP);
    controls.push(play);

    if state.trimming {
        let (w, h) = (px(PUSH_DIP.0), px(PUSH_DIP.1));
        let apply_state = if state.busy.is_some() {
            ControlState::Disabled
        } else {
            ControlState::Normal
        };
        let apply_left = area.right - w;
        let cancel_left = apply_left - px(PUSH_GAP_DIP) - w;
        controls.push(at(
            ControlId::TrimCancel,
            ControlState::Normal,
            cancel_left,
            w,
            h,
        ));
        controls.push(at(ControlId::TrimApply, apply_state, apply_left, w, h));
        return plain_bar(area, controls, scale_percent);
    }

    let mut volume = at(
        ControlId::ClipVolume,
        ControlState::Normal,
        time_right,
        icon,
        icon,
    );
    if state.muted {
        volume.icon = MUTE;
    }
    controls.push(volume);

    // From the right edge: Delete, a divider, the folder, Save as and Copy, a divider,
    // Create GIF and Trim. A temporary clip starts at Save as.
    let mut right = area.right;
    let divider_room = Metrics::at(scale_percent).divider_room();
    let mut tail = Vec::new();
    if !state.temporary {
        tail.push(at(
            ControlId::ClipDelete,
            ControlState::Normal,
            right - icon,
            icon,
            icon,
        ));
        right -= icon + divider_room;
    }
    let icons: &[ControlId] = if state.temporary {
        &[ControlId::ClipSaveAs, ControlId::ClipCopy]
    } else {
        &[
            ControlId::ClipFolder,
            ControlId::ClipSaveAs,
            ControlId::ClipCopy,
        ]
    };
    for &id in icons {
        tail.push(at(id, ControlState::Normal, right - icon, icon, icon));
        right -= icon + gap;
    }
    right += gap;
    right -= divider_room;
    for (id, label) in [
        (ControlId::ClipGif, GIF_LABEL_DIP),
        (ControlId::ClipTrim, TRIM_LABEL_DIP),
    ] {
        let w = px(2.0 * LABELLED_PAD_DIP + LABELLED_ICON_DIP + LABELLED_GAP_DIP + label);
        tail.push(at(id, ControlState::Normal, right - w, w, icon));
        right -= w + gap;
    }
    tail.reverse();
    controls.extend(tail);
    plain_bar(area, controls, scale_percent)
}

/// How the clip window's controls are painted.
#[derive(Clone, Copy)]
pub struct ClipLook<'a> {
    /// Dark theme.
    pub dark: bool,
    /// The accent colour, `[b, g, r, a]`.
    pub accent: [u8; 4],
    /// The control with the keyboard focus, if any.
    pub focus: Option<ControlId>,
    /// The moment of the animations: button blends; a flyout's, panel's or dialog's
    /// opening (`flyout_reveal`).
    pub motion: &'a Motion,
    /// Where the panels' shadows (and acrylic backdrops) are kept between frames.
    pub backdrop: &'a Backdrop,
    /// What is under the panels, for their acrylic; opaque without.
    pub behind: Option<Behind<'a>>,
}

fn px_f(dip: f32, scale: u32) -> f32 {
    dip_to_px(dip, scale) as f32
}

fn icon_style(scale: u32) -> TextStyle {
    TextStyle {
        family: ICON_FONT,
        size: px_f(ICON_DIP, scale),
        weight: 400,
        align: TextAlign::Center,
    }
}

/// The old and new glyph opacities for a cross-fade at `k` (0.0 to 1.0).
fn glyph_cross_fade_alphas(k: f32) -> (f32, f32) {
    let k = k.clamp(0.0, 1.0);
    (1.0 - k, k)
}

/// Paints an icon or labelled button `c` of `bar` (subtle: no fill at rest), with the
/// focus ring when `look` gives it the focus; an entry in `glyph_fades` matching `c.id`
/// cross-fades the old glyph into the current one.
pub(crate) fn paint_subtle_button(
    p: &mut Painter<'_>,
    bar: &Bar,
    c: &Control,
    look: &ClipLook<'_>,
    glyph_fades: &[(ControlId, char, f32)],
) {
    let scale = bar.scale_percent;
    let r = RectF::from(c.rect);
    let radius = px_f(BUTTON_RADIUS_DIP, scale);
    let (fill, ink) = button_look(bar, c, look.dark, look.accent, look.motion);
    if fill[3] > 0 {
        p.fill_round_rect(r, radius, fill);
    }
    let label = clip_label(c.id);
    if label.is_empty() {
        let style = icon_style(scale);
        if let Some(&(_, old, k)) = glyph_fades.iter().find(|g| g.0 == c.id && g.2 < 1.0) {
            let (out_a, in_a) = glyph_cross_fade_alphas(k);
            if out_a > 0.0 {
                glyph(p, old, r, &style, fade(ink, out_a));
            }
            if in_a > 0.0 {
                glyph(p, c.icon, r, &style, fade(ink, in_a));
            }
        } else {
            glyph(p, c.icon, r, &style, ink);
        }
    } else {
        let left = r.left + px_f(LABELLED_PAD_DIP, scale);
        let icon_r = RectF {
            left,
            right: left + px_f(LABELLED_ICON_DIP, scale),
            ..r
        };
        glyph(p, c.icon, icon_r, &icon_style(scale), ink);
        let text_r = RectF {
            left: icon_r.right + px_f(LABELLED_GAP_DIP, scale),
            // DirectWrite centres Segoe UI's line box a DIP low (as the menus' labels).
            top: r.top - px_f(1.0, scale),
            bottom: r.bottom - px_f(1.0, scale),
            ..r
        };
        let style = TextStyle {
            family: UI_FONT,
            size: px_f(14.0, scale),
            weight: 400,
            align: TextAlign::Start,
        };
        p.text(label, text_r, &style, ink);
    }
    if look.focus == Some(c.id) {
        focus_ring_around(p, r, radius, scale, look.dark);
    }
}

/// Paints a WinUI button `c` (accent with `accent`) and its focus ring, blending from its
/// previous look when `look.motion` carries one.
pub(crate) fn paint_text_button(
    p: &mut Painter<'_>,
    c: &Control,
    scale: u32,
    accent: bool,
    look: &ClipLook<'_>,
) {
    let r = RectF::from(c.rect);
    paint_push_button_blended(
        p,
        r,
        clip_label(c.id),
        None,
        accent.then_some(look.accent),
        c.state,
        look.motion.blend(c.id),
        look.dark,
        scale,
    );
    if look.focus == Some(c.id) {
        let radius = px_f(BUTTON_RADIUS_DIP, scale);
        focus_ring_around(p, r, radius, scale, look.dark);
    }
}

/// Paints the clip bar `bar` ([`clip_bar`]) for `state` on the window's Mica.
pub fn paint_clip_bar(p: &mut Painter<'_>, bar: &Bar, state: &ClipBarState, look: &ClipLook<'_>) {
    let busy_fade = if state.busy.is_some() { 1.0 } else { 0.0 };
    state.paint_smooth(
        p,
        bar,
        look,
        1.0,
        None,
        busy_fade,
        state.busy.as_deref(),
        &[],
    );
}

impl ClipBarState {
    /// Paints the clip bar with its transitions: Play stays solid while the rest of the row
    /// cross-fades with `ghost` (`BLEND`), the time readout cross-fades with `busy_text` at
    /// `busy_fade` (`TIP`), and `glyph_fades` cross-fade toggled icons (`STATE_BLEND`).
    #[allow(clippy::too_many_arguments, reason = "clip bar transition state")]
    pub fn paint_smooth(
        &self,
        p: &mut Painter<'_>,
        bar: &Bar,
        look: &ClipLook<'_>,
        live_opacity: f32,
        ghost: Option<(&Bar, &ClipBarState, f32)>,
        busy_fade: f32,
        busy_text: Option<&str>,
        glyph_fades: &[(ControlId, char, f32)],
    ) {
        if let Some(play) = bar.controls.iter().find(|c| c.id == ControlId::ClipPlay) {
            paint_subtle_button(p, bar, play, look, glyph_fades);
        }
        let scale = bar.scale_percent;
        let rest_area = RectF::from(bar.rect).grow(px_f(4.0, scale));
        if let Some((old_bar, old_state, ghost_opacity)) = ghost {
            let ga = ghost_opacity.clamp(0.0, 1.0);
            if ga > 0.0 {
                let ghost_look = ClipLook {
                    focus: None,
                    motion: &Motion::SETTLED,
                    ..*look
                };
                let old_busy = if old_state.busy.is_some() { 1.0 } else { 0.0 };
                p.opacity_within(rest_area, ga, |p| {
                    paint_clip_bar_rest(
                        p,
                        old_bar,
                        old_state,
                        &ghost_look,
                        old_busy,
                        old_state.busy.as_deref(),
                        glyph_fades,
                    );
                });
            }
        }
        let la = live_opacity.clamp(0.0, 1.0);
        if la >= 1.0 {
            paint_clip_bar_rest(p, bar, self, look, busy_fade, busy_text, glyph_fades);
        } else if la > 0.0 {
            p.opacity_within(rest_area, la, |p| {
                paint_clip_bar_rest(p, bar, self, look, busy_fade, busy_text, glyph_fades);
            });
        }
    }
}

/// Paints everything in the clip bar except Play (the buttons that swap on trim mode, the
/// divider, the "Keeps …" readout, and the time / busy status cross-fade).
fn paint_clip_bar_rest(
    p: &mut Painter<'_>,
    bar: &Bar,
    state: &ClipBarState,
    look: &ClipLook<'_>,
    busy_fade: f32,
    busy_text: Option<&str>,
    glyph_fades: &[(ControlId, char, f32)],
) {
    let scale = bar.scale_percent;
    let t = theme(look.dark);
    for c in &bar.controls {
        match c.id {
            ControlId::ClipPlay => {}
            ControlId::TrimApply => paint_text_button(p, c, scale, true, look),
            ControlId::TrimCancel => paint_text_button(p, c, scale, false, look),
            _ => paint_subtle_button(p, bar, c, look, glyph_fades),
        }
    }

    // The dividers between Create GIF and Copy, and between the folder and Delete.
    let find = |id| bar.controls.iter().find(|c| c.id == id).map(|c| c.rect);
    for (before, after) in [
        (ControlId::ClipGif, ControlId::ClipCopy),
        (ControlId::ClipFolder, ControlId::ClipDelete),
    ] {
        let (Some(a), Some(b)) = (find(before), find(after)) else {
            continue;
        };
        let w = px_f(1.0, scale).max(1.0);
        let h = px_f(DIVIDER_HEIGHT_DIP, scale);
        let x = ((a.right + b.left) as f32 / 2.0 - w / 2.0).round();
        let mid = (bar.rect.top + bar.rect.bottom) as f32 / 2.0;
        p.fill_rect(
            RectF {
                left: x,
                top: (mid - h / 2.0).round(),
                right: x + w,
                bottom: (mid + h / 2.0).round(),
            },
            t.divider,
        );
    }

    // The time after Play, or the work going on in its place.
    let Some(play) = find(ControlId::ClipPlay) else {
        return;
    };
    let left = play.right as f32 + px_f(TIME_BEFORE_DIP, scale);
    let raise = px_f(1.0, scale);
    let r = RectF {
        left,
        top: bar.rect.top as f32 - raise,
        right: bar.rect.right as f32,
        bottom: bar.rect.bottom as f32 - raise,
    };
    let style = TextStyle {
        family: UI_FONT,
        size: px_f(TIME_TEXT_DIP, scale),
        weight: 400,
        align: TextAlign::Start,
    };
    // Trim mode: what the kept part keeps (once there is one), before Cancel.
    if state.trimming
        && state.kept_frames > 0
        && let Some(cancel) = find(ControlId::TrimCancel)
    {
        let parts = kept_parts(state);
        let [lead, kept, tail] = parts.each_ref().map(ElapsedText::as_str);
        let strong = TextStyle {
            weight: 600,
            ..style
        };
        let widths = [
            // A trailing space is not measured: "Keeps x" less the "x" is "Keeps " whole.
            (p.text_width("Keeps x", &style) - p.text_width("x", &style)).ceil(),
            p.passing_width(kept, &strong).ceil(),
            p.passing_width(tail, &style).ceil(),
        ];
        let mut x = cancel.left as f32 - px_f(KEPT_GAP_DIP, scale) - widths.iter().sum::<f32>();
        for ((text, w), (s, ink)) in [lead, kept, tail].iter().zip(widths).zip([
            (&style, t.icon_secondary),
            (&strong, t.icon),
            (&style, t.icon_secondary),
        ]) {
            p.text_passing(
                text,
                RectF {
                    left: x,
                    right: x + w + px_f(2.0, scale),
                    ..r
                },
                s,
                ink,
            );
            x += w;
        }
    }
    let busy_a = if busy_text.is_some() {
        busy_fade.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let time_a = 1.0 - busy_a;
    if time_a > 0.0 {
        let (now, rest) = time_parts(state);
        let strong = TextStyle {
            weight: 600,
            ..style
        };
        let w = p.passing_width(now.as_str(), &strong);
        p.text_passing(now.as_str(), r, &strong, fade(t.icon, time_a));
        if !rest.as_str().is_empty() {
            p.text_passing(
                rest.as_str(),
                RectF {
                    left: left + w,
                    ..r
                },
                &style,
                fade(t.icon_secondary, time_a),
            );
        }
    }
    if let Some(busy) = busy_text
        && busy_a > 0.0
    {
        p.text_passing(busy, r, &style, fade(t.icon, busy_a));
    }
}

/// The volume flyout: Mute and the volume slider, over the Volume button.
#[derive(Debug, Clone, PartialEq)]
pub struct VolumeFlyout {
    /// The panel and its Mute button ([`ControlId::ClipMute`]).
    pub bar: Bar,
    /// The volume, 0 to 100.
    pub slider: Slider,
}

/// The volume flyout's padding, the slider's room and the value's, in DIPs.
const VOLUME_PAD_DIP: f32 = 6.0;
const VOLUME_SLIDER_DIP: f32 = 120.0;
const VOLUME_VALUE_DIP: f32 = 28.0;
const VOLUME_GAP_DIP: f32 = 8.0;
const VOLUME_END_DIP: f32 = 12.0;
/// The slider's thumb and track, in DIPs (the flyouts' slider).
const THUMB_DIP: f32 = 20.0;
const TRACK_DIP: f32 = 4.0;
/// Space between a flyout or panel and what it opens from, in DIPs (the flyouts').
pub(crate) const OPEN_GAP_DIP: f32 = 4.0;

/// The volume flyout over the Volume button `button` at `scale_percent`: Mute right above
/// the button, then the slider at `volume` (0.0 to 1.0) and its value. Muted, Mute reads
/// "Unmute (M)".
pub fn volume_flyout(button: Rect, scale_percent: u32, volume: f32, muted: bool) -> VolumeFlyout {
    let px = |dip: f32| dip_to_px(dip, scale_percent);
    let pad = px(VOLUME_PAD_DIP);
    let side = button.right - button.left;
    let w = pad
        + side
        + px(VOLUME_GAP_DIP
            + VOLUME_SLIDER_DIP
            + VOLUME_GAP_DIP
            + VOLUME_VALUE_DIP
            + VOLUME_END_DIP);
    let h = 2 * pad + side;
    let left = button.left - pad;
    let bottom = button.top - px(OPEN_GAP_DIP);
    let rect = Rect {
        left,
        top: bottom - h,
        right: left + w,
        bottom,
    };
    let mut mute = clip_control(ControlId::ClipMute, ControlState::Normal);
    mute.rect = Rect {
        left: left + pad,
        top: rect.top + pad,
        right: left + pad + side,
        bottom: rect.top + pad + side,
    };
    if muted {
        mute.tooltip = "Unmute (M)";
        mute.icon = MUTE;
    }
    let half = px(THUMB_DIP) / 2;
    let slider_left = mute.rect.right + px(VOLUME_GAP_DIP);
    let cy = (rect.top + rect.bottom) / 2;
    let track = Rect {
        left: slider_left + half,
        top: cy - px(TRACK_DIP) / 2,
        right: slider_left + px(VOLUME_SLIDER_DIP) - half,
        bottom: cy - px(TRACK_DIP) / 2 + px(TRACK_DIP),
    };
    let slider = Slider::new(track, px(THUMB_DIP), 0.0, 100.0, (volume * 100.0).round());
    VolumeFlyout {
        bar: plain_bar(rect, vec![mute], scale_percent),
        slider,
    }
}

/// Paints with `paint` something opening above what it comes from, at `reveal` (the
/// flyouts' opening: a fade and a slide up from below); `None`: in place.
pub(crate) fn opening_above(
    p: &mut Painter<'_>,
    motion: &Motion,
    scale: u32,
    paint: impl FnOnce(&mut Painter<'_>),
) {
    match motion.flyout_parts() {
        None => paint(p),
        Some((opacity, slide)) => {
            let opacity = opacity.clamp(0.0, 1.0);
            if opacity <= 0.0 {
                return;
            }
            let dy = ((1.0 - slide.clamp(0.0, 1.0)) * px_f(FLYOUT_SLIDE_DIP, scale)).round();
            p.translate(0.0, dy, |p| {
                let bounds = RectF::from(p.area_shown().unwrap_or_default());
                p.opacity_within(bounds, opacity, paint);
            });
        }
    }
}

/// Like [`opening_above`], bounding the opacity layer to `bounds`.
fn opening_above_within(
    p: &mut Painter<'_>,
    bounds: RectF,
    motion: &Motion,
    scale: u32,
    paint: impl FnOnce(&mut Painter<'_>),
) {
    match motion.flyout_parts() {
        None => paint(p),
        Some((opacity, slide)) => {
            let opacity = opacity.clamp(0.0, 1.0);
            if opacity <= 0.0 {
                return;
            }
            let dy = ((1.0 - slide.clamp(0.0, 1.0)) * px_f(FLYOUT_SLIDE_DIP, scale)).round();
            p.translate(0.0, dy, |p| p.opacity_within(bounds, opacity, paint));
        }
    }
}

/// Paints `panel_rect` as the flyouts' panel: acrylic over `look.behind`, opaque without.
pub(crate) fn paint_panel(p: &mut Painter<'_>, panel_rect: Rect, scale: u32, look: &ClipLook<'_>) {
    let under = look.behind.map(|b| Under {
        image: b.image,
        origin: b.origin,
        backdrop: look.backdrop,
        dim: 0.0,
        hole: &[],
    });
    panel(
        p,
        panel_rect,
        scale,
        look.dark,
        8.0,
        look.backdrop,
        under.as_ref(),
    );
}

/// Paints the volume flyout `f`.
pub fn paint_volume_flyout(p: &mut Painter<'_>, f: &VolumeFlyout, look: &ClipLook<'_>) {
    f.paint_smooth(p, look, 6.0, None);
}

impl VolumeFlyout {
    /// Paints the volume flyout with eased slider thumb inner radius `thumb_inner_dip` and
    /// an optional mute glyph cross-fade.
    pub fn paint_smooth(
        &self,
        p: &mut Painter<'_>,
        look: &ClipLook<'_>,
        thumb_inner_dip: f32,
        glyph_fade: Option<(ControlId, char, f32)>,
    ) {
        let scale = self.bar.scale_percent;
        let fades = glyph_fade.into_iter().collect::<Vec<_>>();
        let bounds = RectF::from(self.bar.rect).grow(px_f(48.0, scale));
        opening_above_within(p, bounds, look.motion, scale, |p| {
            let t = theme(look.dark);
            paint_panel(p, self.bar.rect, scale, look);
            for c in &self.bar.controls {
                paint_subtle_button(p, &self.bar, c, look, &fades);
            }
            let s = &self.slider;
            let parts = slider_parts(s, thumb_centre_px(thumb_inner_dip, scale));
            paint_slider(p, &parts, look.accent, look.dark, scale);
            let track = parts.track;
            let value = RectF {
                left: track.right + px_f(THUMB_DIP / 2.0 + VOLUME_GAP_DIP, scale),
                top: self.bar.rect.top as f32,
                right: self.bar.rect.right as f32 - px_f(VOLUME_END_DIP, scale),
                bottom: self.bar.rect.bottom as f32,
            };
            let style = TextStyle {
                family: UI_FONT,
                size: px_f(14.0, scale),
                weight: 400,
                align: TextAlign::End,
            };
            let shown = format!("{}", s.value.round() as i32);
            p.text_passing(&shown, value, &style, t.icon_secondary);
        });
    }
}

/// The question Delete asks when the Recycle Bin cannot take the clip (turned off for its
/// drive, or the clip too big for it), as File Explorer asks: Delete (the accent, the
/// default) deletes it for good, Cancel keeps it.
pub const CLIP_DELETE_FOR_GOOD: DialogContent = DialogContent {
    title: "Delete this video permanently?",
    message: "This video can\u{2019}t go to the Recycle Bin, so you won\u{2019}t be able to restore it.",
    lines: 2,
    buttons: &[
        (ControlId::DialogPrimary, "Delete"),
        (ControlId::DialogClose, "Cancel"),
    ],
};

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> ClipBarState {
        ClipBarState {
            playing: false,
            muted: false,
            volume: 1.0,
            position_ms: 12_000,
            duration_ms: 42_000,
            trimming: false,
            busy: None,
            kept_ms: 0,
            kept_frames: 0,
            temporary: false,
        }
    }

    /// Trim mode reads to the millisecond: the playhead alone, and what the kept part keeps.
    #[test]
    fn trim_mode_reads_to_the_millisecond() {
        assert_eq!(format_exact(7_567), "0:07.567");
        assert_eq!(format_exact(19_333), "0:19.333");
        assert_eq!(format_exact(3_723_075), "1:02:03.075");
        let trim = ClipBarState {
            trimming: true,
            position_ms: 15_550,
            kept_ms: 19_333,
            kept_frames: 1160,
            ..state()
        };
        let (now, rest) = time_parts(&trim);
        assert_eq!((now.as_str(), rest.as_str()), ("0:15.550", ""));
        assert_eq!(
            kept_parts(&trim).each_ref().map(ElapsedText::as_str),
            ["Keeps ", "0:19.333", " \u{b7} 1160 frames"]
        );
        let one = ClipBarState {
            kept_frames: 1,
            ..trim
        };
        assert_eq!(kept_parts(&one)[2].as_str(), " \u{b7} 1 frame");
    }

    #[test]
    fn clip_readouts_fit_even_the_largest_times_and_frame_counts() {
        let full = ClipBarState {
            position_ms: u64::MAX,
            duration_ms: u64::MAX,
            kept_frames: u64::MAX,
            ..state()
        };
        let elapsed = super::super::record_bar::format_elapsed(u64::MAX);
        assert_eq!(format_exact(u64::MAX), format!("{elapsed}.615"));
        let (now, rest) = time_parts(&full);
        assert_eq!(now.as_str(), elapsed);
        assert_eq!(rest.as_str(), format!(" / {elapsed}"));
        assert_eq!(
            kept_parts(&full)[2].as_str(),
            format!(" · {} frames", u64::MAX)
        );
    }

    #[test]
    fn the_bar_spans_its_area_in_tab_order() {
        let area = Rect {
            left: 16,
            top: 400,
            right: 666,
            bottom: 444,
        };
        let bar = clip_bar(area, 100, &state());
        let ids: Vec<ControlId> = bar.controls.iter().map(|c| c.id).collect();
        use ControlId::*;
        assert_eq!(
            ids,
            [
                ClipPlay, ClipVolume, ClipTrim, ClipGif, ClipCopy, ClipSaveAs, ClipFolder,
                ClipDelete
            ]
        );
        assert_eq!(bar.controls[0].rect.left, 16);
        // Delete at the right end, a divider's room apart from the folder, as Copy is from
        // Create GIF.
        let room = Metrics::at(100).divider_room();
        assert_eq!(bar.controls[7].rect.right, 666);
        assert_eq!(bar.controls[7].rect.left - bar.controls[6].rect.right, room);
        assert_eq!(bar.controls[4].rect.left - bar.controls[3].rect.right, room);
        assert_eq!(bar.controls[7].tooltip, "Delete (Del)");
        assert!(
            bar.controls
                .windows(2)
                .all(|w| w[0].rect.right <= w[1].rect.left)
        );
        let trimming = clip_bar(
            area,
            100,
            &ClipBarState {
                trimming: true,
                busy: Some("Trimming 40%".into()),
                ..state()
            },
        );
        let ids: Vec<ControlId> = trimming.controls.iter().map(|c| c.id).collect();
        assert_eq!(ids, [ClipPlay, TrimCancel, TrimApply]);
        assert_eq!(trimming.controls[2].state, ControlState::Disabled);
    }

    /// A temporary clip (auto-save off) has no folder and no Delete: Save as ends the row
    /// at its right edge, the rest where it is for a saved clip.
    #[test]
    fn a_temporary_clip_s_bar_ends_with_save_as() {
        let area = Rect {
            left: 16,
            top: 400,
            right: 666,
            bottom: 444,
        };
        let bar = clip_bar(
            area,
            100,
            &ClipBarState {
                temporary: true,
                ..state()
            },
        );
        let ids: Vec<ControlId> = bar.controls.iter().map(|c| c.id).collect();
        use ControlId::*;
        assert_eq!(
            ids,
            [
                ClipPlay, ClipVolume, ClipTrim, ClipGif, ClipCopy, ClipSaveAs
            ]
        );
        assert_eq!(bar.controls[5].rect.right, 666);
        let room = Metrics::at(100).divider_room();
        assert_eq!(bar.controls[4].rect.left - bar.controls[3].rect.right, room);
        let saved = clip_bar(area, 100, &state());
        assert_eq!(bar.controls[..2], saved.controls[..2]);
    }

    #[test]
    fn glyph_cross_fade_amounts() {
        assert_eq!(glyph_cross_fade_alphas(0.0), (1.0, 0.0));
        assert_eq!(glyph_cross_fade_alphas(0.25), (0.75, 0.25));
        assert_eq!(glyph_cross_fade_alphas(1.0), (0.0, 1.0));
        assert_eq!(glyph_cross_fade_alphas(-0.5), (1.0, 0.0));
        assert_eq!(glyph_cross_fade_alphas(1.5), (0.0, 1.0));
    }
}
