//! A segmented control: a few choices side by side in a bar's quiet tray (no edge, a faint
//! fill), the chosen one on a raised white thumb and labelled (14/20 semibold), the others
//! shown by their icon alone, each naming itself in a tooltip. One tab stop; the arrow keys
//! move the choice, as in WinUI.
//!
//! A new choice opens to show its name while the last one closes to its icon, and the
//! thumb slides between them over the motion table's 250 ms (on the open curve: under way at
//! once, a soft landing; a name shows only once its segment is mostly open), as the capture bar's
//! Photo/Video pill. Every width is known before layout (the names are measured),
//! so the fill never waits a frame for the layout to report where a segment went.

use std::rc::Rc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, BoxShadow, ElementId, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    KeyDownEvent, ParentElement as _, RenderOnce, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, px, svg,
};
use gpui_base::transition;

use crate::theme::{FONT_TEXT, palette, text_width};
use crate::widgets::controls::{focus_ring, shows_focus};
use crate::widgets::motion::{hover_fade, set_hover, settle};
use crate::widgets::tooltip::{tip, tip_delay_in};

/// What choosing a segment does, with its index.
type SelectHandler = Rc<dyn Fn(usize, &mut Window, &mut App)>;

/// How long a segment takes to open to show its name, or close to its icon, and the thumb's
/// edges to follow it.
const MOVE: Duration = crate::widgets::motion::REVEAL;

/// A segment's sides, its icon and the gap before its name.
const PAD: f32 = 9.0;
const ICON: f32 = 16.0;
const ICON_GAP: f32 = 7.0;
/// A segment's height, the well's inset and the space between segments.
const SEG_H: f32 = 28.0;
const INSET: f32 = 2.0;
const GAP: f32 = 2.0;
/// A segment showing its icon alone.
const CLOSED: f32 = PAD + ICON + PAD;
/// The names' size (the type ramp's body).
const TEXT: f32 = 14.0;

/// One choice: a 16 px monochrome SVG (drawn in the text colour) and its name.
pub struct Segment {
    /// The icon's SVG.
    pub icon: &'static [u8],
    /// Its name: shown when chosen, read by screen readers always.
    pub label: &'static str,
    /// Found by tests under this.
    pub selector: &'static str,
}

/// The control.
#[derive(IntoElement)]
pub struct Segmented {
    id: ElementId,
    name: SharedString,
    segments: Vec<Segment>,
    selected: usize,
    on_select: Option<SelectHandler>,
}

impl Segmented {
    /// A control named `name` for screen readers.
    pub fn new(id: impl Into<ElementId>, name: impl Into<SharedString>) -> Segmented {
        Segmented {
            id: id.into(),
            name: name.into(),
            segments: Vec::new(),
            selected: 0,
            on_select: None,
        }
    }

    /// Adds a choice.
    pub fn segment(mut self, segment: Segment) -> Segmented {
        self.segments.push(segment);
        self
    }

    /// The chosen one.
    pub fn selected(mut self, ix: usize) -> Segmented {
        self.selected = ix;
        self
    }

    /// Called with the index of a choice made by a click or an arrow key.
    pub fn on_select(mut self, f: impl Fn(usize, &mut Window, &mut App) + 'static) -> Segmented {
        self.on_select = Some(Rc::new(f));
        self
    }
}

/// Cached measured label widths for a [`Segmented`] instance at one display scale factor,
/// avoiding per-frame DirectWrite shaping calls for static segment labels.
struct LabelWidthCache {
    scale_bits: u32,
    entries: Vec<(&'static str, f32)>,
}

/// The width of `label` in the segments' type, plus a pixel so it never wraps.
fn label_width(label: &'static str, window: &Window) -> f32 {
    text_width(label, TEXT, FontWeight::SEMIBOLD, window) + 1.0
}

/// Test lookup of the raised thumb (`VisualTestContext::debug_bounds`).
pub const THUMB_SELECTOR: &str = "segmented-thumb";

/// A key for one of the control's moving values (zero-allocation tuple id).
fn key_part(id: &ElementId, what: &'static str) -> ElementId {
    ElementId::from((id.clone(), what))
}

/// A key for one indexed segment's moving value (zero-allocation for up to 8 segments).
fn key_ix(id: &ElementId, prefix: &'static str, ix: usize) -> ElementId {
    const W_IDS: [&str; 8] = ["w0", "w1", "w2", "w3", "w4", "w5", "w6", "w7"];
    const SEG_IDS: [&str; 8] = [
        "seg0", "seg1", "seg2", "seg3", "seg4", "seg5", "seg6", "seg7",
    ];
    let static_key = match prefix {
        "w" => W_IDS.get(ix).copied(),
        "seg" => SEG_IDS.get(ix).copied(),
        _ => None,
    };
    let part: SharedString = static_key
        .map(SharedString::new_static)
        .unwrap_or_else(|| SharedString::from(format!("{prefix}{ix}")));
    ElementId::from((id.clone(), part))
}

impl RenderOnce for Segmented {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = palette(cx);
        let id = self.id.clone();
        let focus = window
            .use_keyed_state(ElementId::from((id.clone(), "focus")), cx, |_, cx| {
                cx.focus_handle()
            })
            .read(cx)
            .clone()
            .tab_stop(true);
        let ring = shows_focus(&focus, window);
        let count = self.segments.len();
        let selected = self.selected.min(count.saturating_sub(1));
        let on_select = self.on_select.clone();
        let raised = p.chip;
        let lift = p.chip_shadow;

        // Measure each segment's label once per scale factor and cache across frames.
        let scale_bits = window.scale_factor().to_bits();
        let width_cache =
            window.use_keyed_state(ElementId::from((id.clone(), "label-widths")), cx, |_, _| {
                LabelWidthCache {
                    scale_bits: 0,
                    entries: Vec::new(),
                }
            });
        let cache_hit = {
            let c = width_cache.read(cx);
            c.scale_bits == scale_bits
                && c.entries.len() == count
                && c.entries
                    .iter()
                    .zip(&self.segments)
                    .all(|((cached_label, _), seg)| *cached_label == seg.label)
        };
        if !cache_hit {
            let measured: Vec<(&'static str, f32)> = self
                .segments
                .iter()
                .map(|s| (s.label, label_width(s.label, window)))
                .collect();
            width_cache.update(cx, |c, _| {
                c.scale_bits = scale_bits;
                c.entries = measured;
            });
        }

        // Each segment's width now, and how far its name shows; and where each comes to rest.
        let mut widths = Vec::with_capacity(count);
        let mut ends = Vec::with_capacity(count);
        let mut opens = Vec::with_capacity(count);
        for ix in 0..count {
            let text_w = width_cache.read(cx).entries[ix].1;
            let full = CLOSED + ICON_GAP + text_w;
            let end = if ix == selected { full } else { CLOSED };
            let w: f32 = transition(key_ix(&id, "w", ix), end, settle(MOVE), window, cx);
            widths.push(w);
            ends.push(end);
            opens.push(((w - CLOSED) / (full - CLOSED)).clamp(0.0, 1.0));
        }
        // The raised fill follows the chosen segment, each edge gliding to where the segment
        // comes to rest: on the widths' curve and time, so it moves with them and lands with
        // them (a target taken from the widths in flight would move every frame, and each
        // edge would start its glide again, trailing and landing a whole glide later).
        let left: f32 = ends[..selected].iter().map(|w| w + GAP).sum();
        let right = left + ends.get(selected).copied().unwrap_or(CLOSED);
        let mut edge = |what: &'static str, target: f32| -> f32 {
            transition(key_part(&id, what), target, settle(MOVE), window, cx)
        };
        let fill_l = edge("l", left);
        let fill_r = edge("r", right);

        let hovers: Vec<_> = (0..count)
            .map(|ix| hover_fade(&key_ix(&id, "seg", ix), window, cx))
            .collect();

        div()
            .id(id.clone())
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(GAP))
            .p(px(INSET))
            .rounded(px(crate::theme::RADIUS_CONTROL))
            .bg(p.quiet)
            .role(Role::RadioGroup)
            .aria_label(self.name)
            .track_focus(&focus)
            .when_some(on_select.clone(), |this, f| {
                this.on_key_down(move |e: &KeyDownEvent, window, cx| {
                    let to = match e.keystroke.key.as_str() {
                        "left" | "up" => selected.saturating_sub(1),
                        "right" | "down" => (selected + 1).min(count.saturating_sub(1)),
                        "home" => 0,
                        "end" => count.saturating_sub(1),
                        _ => return,
                    };
                    cx.stop_propagation();
                    if to != selected {
                        f(to, window, cx);
                    }
                })
            })
            // The raised thumb, under the segments.
            .child(
                div()
                    .debug_selector(|| THUMB_SELECTOR.into())
                    .absolute()
                    .top(px(INSET))
                    .left(px(INSET + fill_l))
                    .w(px((fill_r - fill_l).max(0.0)))
                    .h(px(SEG_H))
                    .rounded(px(crate::theme::RADIUS_INNER))
                    .bg(raised)
                    .when(!p.high_contrast, |this| {
                        this.shadow(if p.dark {
                            vec![
                                BoxShadow::new(px(0.0), px(1.0), Hsla::black().opacity(lift))
                                    .blur_radius(px(2.0)),
                                BoxShadow::new(px(0.0), px(1.0), Hsla::white().opacity(0.07))
                                    .inset(),
                            ]
                        } else {
                            vec![
                                BoxShadow::new(px(0.0), px(1.0), Hsla::black().opacity(lift))
                                    .blur_radius(px(2.0)),
                                BoxShadow::new(px(0.0), px(0.0), p.card_stroke)
                                    .spread_radius(px(0.5))
                                    .inset(),
                            ]
                        })
                    }),
            )
            .children({
                let delay = tip_delay_in(cx);
                self.segments.into_iter().enumerate().map(move |(ix, s)| {
                    let on = ix == selected;
                    let label = s.label;
                    let selector = s.selector;
                    let open = opens[ix];
                    let (hover, lit) = hovers[ix].clone();
                    let lit = if on { 0.0 } else { lit };
                    let ink = if p.high_contrast && (on || lit > 0.0) {
                        p.on_accent
                    } else if on {
                        p.text
                    } else {
                        p.text_secondary.blend(p.text.opacity(lit))
                    };
                    div()
                        .id(ElementId::NamedInteger(
                            SharedString::new_static(selector),
                            ix as u64,
                        ))
                        .relative()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(ICON_GAP))
                        .h(px(SEG_H))
                        .w(px(widths[ix]))
                        .pl(px(PAD))
                        .overflow_hidden()
                        .rounded(px(crate::theme::RADIUS_INNER))
                        .font_family(FONT_TEXT)
                        .text_size(px(TEXT))
                        .text_color(ink)
                        .whitespace_nowrap()
                        .role(Role::RadioButton)
                        .aria_label(label)
                        .aria_selected(on)
                        .debug_selector(move || selector.to_owned())
                        .when(lit > 0.0, |this| this.bg(p.quiet_hover.opacity(lit)))
                        .on_hover(set_hover(hover))
                        .when(!on, |this| {
                            this.cursor_pointer()
                                .active(move |st| {
                                    let st = st.bg(p.quiet_pressed);
                                    if p.high_contrast {
                                        st.text_color(p.on_accent)
                                    } else {
                                        st
                                    }
                                })
                                .tooltip(tip(label))
                                .tooltip_show_delay(delay)
                        })
                        .when_some(on_select.clone().filter(|_| !on), |this, f| {
                            this.on_click(move |_, window, cx| f(ix, window, cx))
                        })
                        .child(
                            svg()
                                .flex_none()
                                .size(px(ICON))
                                .data(s.icon)
                                .text_color(ink),
                        )
                        .when(open > 0.0, |this| {
                            this.child(
                                div()
                                    .flex_none()
                                    .when(on, |this| this.font_weight(FontWeight::SEMIBOLD))
                                    .opacity(label_opacity(open))
                                    .child(label),
                            )
                        })
                })
            })
            .when(ring, |this| {
                this.child(focus_ring(crate::theme::RADIUS_CONTROL, &p))
            })
    }
}

/// How opaque a segment's name is when `open` of it shows (0 closed to its icon, 1 open):
/// hidden until 60 % shows, then easing in, so a name cut mid-word is never seen.
fn label_opacity(open: f32) -> f32 {
    let x = ((open - 0.6) / 0.4).clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

#[cfg(test)]
mod tests {
    use gpui::{
        Context, IntoElement, Render, TestAppContext, VisualTestContext, Window, div, prelude::*,
    };

    use super::{MOVE, Segment, Segmented, THUMB_SELECTOR, label_opacity};

    /// A name is hidden while its segment is cut to less than 60 %, whole when open.
    #[test]
    fn a_half_open_segment_shows_no_name() {
        assert_eq!(label_opacity(0.0), 0.0);
        assert_eq!(label_opacity(0.6), 0.0);
        assert!(label_opacity(0.8) > 0.4 && label_opacity(0.8) < 0.6);
        assert_eq!(label_opacity(1.0), 1.0);
    }

    const SEGMENTS: [&str; 3] = ["seg-a", "seg-b", "seg-c"];

    /// A window holding one control, its choice set from outside.
    struct Host(usize);

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let mut control = Segmented::new("test", "Test").selected(self.0);
            for (selector, label) in SEGMENTS
                .into_iter()
                .zip(["Rectangle", "Window", "Freeform"])
            {
                control = control.segment(Segment {
                    icon: b"<svg xmlns='http://www.w3.org/2000/svg'/>",
                    label,
                    selector,
                });
            }
            div().p_4().child(control)
        }
    }

    fn draw(cx: &mut VisualTestContext) {
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
    }

    /// A new choice: once its glide is over the thumb sits exactly on the chosen segment
    /// and asks for no more frames (it once chased the moving segments for a second glide).
    #[gpui::test]
    fn the_thumb_lands_with_the_segments(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let (host, cx) = cx.add_window_view(|_, _| Host(0));
        draw(cx);
        host.update(cx, |host, cx| {
            host.0 = 2;
            cx.notify();
        });
        draw(cx);
        cx.executor().advance_clock(MOVE + MOVE / 10);
        draw(cx);
        let thumb = cx.debug_bounds(THUMB_SELECTOR).expect("the thumb");
        let chosen = cx.debug_bounds(SEGMENTS[2]).expect("the chosen segment");
        let near = |a: gpui::Pixels, b: gpui::Pixels| (f32::from(a) - f32::from(b)).abs() < 0.01;
        assert!(
            near(thumb.left(), chosen.left()) && near(thumb.right(), chosen.right()),
            "the thumb {thumb:?} on the chosen segment {chosen:?}"
        );
    }
}
