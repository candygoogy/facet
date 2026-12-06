//! Cards, as Windows 11 Settings (WinUI 3) lays out a page: one row per setting (68 px, a
//! glyph, a title, a one-line description and the control on the right), 4 px corners
//! (`ControlCornerRadius`) and a 1 px `CardStrokeColorDefault` border; cards stand 4 px apart,
//! or join into one group where settings depend on each other, the dependent ones hanging
//! indented below their switch (and folding away under it where they mean nothing while it is
//! off). Section headers name groups of cards. A [`SummaryCard`] opens a page with what
//! matters most on it: a clean flat card matching the others.

use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Animation, AnimationExt as _, AnyElement, App, ClickEvent, ElementId, InteractiveElement as _,
    IntoElement, ParentElement, RenderOnce, Role, SharedString, StatefulInteractiveElement as _,
    Styled as _, Window, div, px,
};
use gpui_base::{Transition, transition};

use crate::theme::{TypeRamp as _, palette};
use crate::widgets::DebugSelector;
use crate::widgets::controls::{focus_ring, keyed_focus, shows_focus};
use crate::widgets::icon::{glyph, glyph::CHEVRON_RIGHT};
use crate::widgets::motion::{
    FAST, MeasuredHeight, decelerate, decelerate_at, faded, fold_glide, fold_opacity,
    folded_height, hover_state, measure_height, mix, set_hover,
};

/// The space between cards.
pub const CARD_GAP: f32 = 4.0;
/// A card's corners (WinUI 3 `ControlCornerRadius`).
pub const CARD_RADIUS: f32 = 4.0;

/// Where a row sits in a joined group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Joint {
    #[default]
    Alone,
    First,
    Middle,
    Last,
}

/// What a click on a whole card does.
type ClickHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// One setting's card: a glyph, a title, a description and its control.
#[derive(IntoElement)]
pub struct SettingsCard {
    id: ElementId,
    icon: Option<&'static str>,
    title: SharedString,
    description: Option<SharedString>,
    wrap: bool,
    controls: Vec<AnyElement>,
    child: bool,
    compact: bool,
    title_element: Option<AnyElement>,
    disabled: bool,
    joint: Joint,
    /// How round its bottom corners are while it is not the last row (0 to 1): the row
    /// above a last row that unfolds or folds hands its rounded foot over gradually.
    foot: f32,
    /// The description fades in as it appears (data that arrives: the languages).
    description_in: bool,
    selector: Option<DebugSelector>,
    on_click: Option<ClickHandler>,
}

impl SettingsCard {
    /// A card titled `title`.
    pub fn new(id: impl Into<ElementId>, title: impl Into<SharedString>) -> SettingsCard {
        SettingsCard {
            id: id.into(),
            icon: None,
            title: title.into(),
            description: None,
            wrap: false,
            controls: Vec::new(),
            child: false,
            compact: false,
            title_element: None,
            disabled: false,
            joint: Joint::Alone,
            foot: 0.0,
            description_in: false,
            selector: None,
            on_click: None,
        }
    }

    /// Its glyph, at the left ([`crate::widgets::icon::glyph`]'s code points).
    pub fn icon(mut self, code: &'static str) -> SettingsCard {
        self.icon = Some(code);
        self
    }

    /// The line under the title; one line, cut with an ellipsis if the window is narrow.
    pub fn description(mut self, text: impl Into<SharedString>) -> SettingsCard {
        self.description = Some(text.into());
        self
    }

    /// Lets the description wrap: for data (a list of languages), not for wording.
    pub fn wrap_description(mut self) -> SettingsCard {
        self.wrap = true;
        self
    }

    /// The description fades in where it appears (167 ms, decelerate): data that arrives
    /// in place of a "Looking…" line.
    pub fn description_fades_in(mut self, fades: bool) -> SettingsCard {
        self.description_in = fades;
        self
    }

    /// A short dependent row of one line (40 high, 10 above and below): a hint.
    pub fn compact(mut self) -> SettingsCard {
        self.compact = true;
        self
    }

    /// Shows `element` in place of the title's text (which screen readers still read).
    pub fn title_element(mut self, element: impl IntoElement) -> SettingsCard {
        self.title_element = Some(element.into_any_element());
        self
    }

    /// A dependent setting: indented under the card it hangs from, a step towards the layer.
    pub fn dependent(mut self) -> SettingsCard {
        self.child = true;
        self
    }

    /// Greyed: its text dims and it takes no hover.
    pub fn disabled(mut self, disabled: bool) -> SettingsCard {
        self.disabled = disabled;
        self
    }

    /// Found by tests under `selector`.
    pub fn test_selector(mut self, selector: impl Into<SharedString>) -> SettingsCard {
        self.selector = Some(DebugSelector::Text(selector.into()));
        self
    }

    /// Setting test selector (`setting-<key>`), formatted lazily inside `debug_selector`.
    pub(crate) fn setting_selector(mut self, key: &'static str) -> SettingsCard {
        self.selector = Some(DebugSelector::setting(key));
        self
    }

    /// The whole card is a link: a click anywhere does `f`, and a chevron or the control
    /// given says where it leads. It takes the keyboard focus as a button does: Tab reaches
    /// it, Enter or Space does `f`, and Windows' focus ring shows around it.
    pub fn on_click(
        mut self,
        f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> SettingsCard {
        self.on_click = Some(Rc::new(f));
        self
    }

    fn joint(mut self, joint: Joint) -> SettingsCard {
        self.joint = joint;
        self
    }

    fn foot(mut self, foot: f32) -> SettingsCard {
        self.foot = foot.clamp(0.0, 1.0);
        self
    }
}

impl ParentElement for SettingsCard {
    /// The controls at the right, in order.
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.controls.extend(elements);
    }
}

impl RenderOnce for SettingsCard {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = palette(cx);
        let r = px(CARD_RADIUS);
        let disabled = self.disabled;
        // Greyed text fades in and out (167 ms, decelerate).
        let grey: f32 = transition(
            ElementId::from((self.id.clone(), "greyed")),
            if disabled { 1.0_f32 } else { 0.0 },
            Transition::new(FAST).easing(decelerate()),
            window,
            cx,
        );
        let title = mix(p.text, p.text_disabled, grey);
        let secondary = mix(p.text_secondary, p.text_disabled, grey);
        let joint = self.joint;
        let first = matches!(joint, Joint::Alone | Joint::First);
        let last = matches!(joint, Joint::Alone | Joint::Last);
        let base_fill = if self.child { p.card_child } else { p.card };
        let link = self.on_click.is_some();
        // A live link card is a tab stop; its ring shows at once, as every focus ring.
        let focus = (link && !disabled).then(|| keyed_focus(&self.id, window, cx));
        let show_ring = focus.as_ref().is_some_and(|f| shows_focus(f, window));
        let name = self.title.clone();
        let ring_selector = show_ring.then(|| self.selector.clone()).flatten();
        let guide_selector = self.child.then(|| self.selector.clone()).flatten();
        // Authentic WinUI 3 SettingsCard: only clickable/link cards respond to hover.
        let (hover, fill) = if link {
            let hover = hover_state(&self.id, window, cx);
            let hovered = *hover.read(cx) && !disabled;
            let fill = faded(
                &self.id,
                "card-fill",
                if hovered { p.card_hover } else { base_fill },
                window,
                cx,
            );
            (Some(hover), fill)
        } else {
            (None, base_fill)
        };
        div()
            .id(self.id)
            .relative()
            .flex()
            .items_center()
            .gap(px(16.0))
            .w_full()
            .min_h(px(match (self.compact, self.child) {
                (true, _) => 40.0,
                (false, true) => 56.0,
                (false, false) => 68.0,
            }))
            .py(px(if self.compact { 10.0 } else { 12.0 }))
            .pr(px(16.0))
            .pl(px(if self.child { 52.0 } else { 16.0 }))
            .bg(fill)
            .border_color(p.card_stroke)
            .border_l_1()
            .border_r_1()
            .border_b_1()
            .when(first, |this| this.border_t_1().rounded_t(r))
            .when(last, |this| this.rounded_b(r))
            .when(!last && self.foot > 0.0, |this| {
                this.rounded_b(px(CARD_RADIUS * self.foot))
            })
            .when_some(self.selector, |this, s| {
                this.debug_selector(move || s.format())
            })
            .when_some(hover, |this, hover| this.on_hover(set_hover(hover)))
            .when(!disabled && link, |this| {
                this.active(|s| s.bg(p.card_pressed))
            })
            .when_some(self.on_click.filter(|_| !disabled), |this, f| {
                this.cursor_pointer()
                    .on_click(move |e, window, cx| f(e, window, cx))
            })
            .when_some(focus, |this, focus| {
                this.track_focus(&focus.tab_stop(true))
                    .role(Role::Button)
                    .aria_label(name)
            })
            .when(self.child, |this| {
                this.child(
                    div()
                        .absolute()
                        .left(px(33.0))
                        .top(px(0.0))
                        .bottom(px(0.0))
                        .w(px(1.0))
                        .bg(p.divider)
                        .when_some(guide_selector, |this, s| {
                            this.debug_selector(move || s.format_with(".guide"))
                        }),
                )
            })
            .when_some(self.icon, |this, code| {
                this.child(glyph(code, 20.0).text_color(title))
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .map(|this| match self.title_element {
                        Some(element) => this.child(element),
                        None => this.child(div().type_body().text_color(title).child(self.title)),
                    })
                    .when_some(self.description, |this, d| {
                        let line = div()
                            .type_caption()
                            .text_color(secondary)
                            .when(!self.wrap, |this| this.truncate())
                            .child(d);
                        if self.description_in {
                            this.child(line.with_animation(
                                "description-in",
                                Animation::new(FAST).with_easing(decelerate_at),
                                |this, t| this.opacity(t),
                            ))
                        } else {
                            this.child(line)
                        }
                    }),
            )
            .when(!self.controls.is_empty(), |this| {
                this.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(10.0))
                        .children(self.controls),
                )
            })
            .when(show_ring, |this| {
                this.child(
                    focus_ring(CARD_RADIUS, &p).when_some(ring_selector, |this, s| {
                        this.debug_selector(move || s.format_with(".focus"))
                    }),
                )
            })
    }
}

/// The chevron at the right of a card that leads somewhere.
pub fn chevron(cx: &App) -> AnyElement {
    glyph(CHEVRON_RIGHT, 12.0)
        .text_color(palette(cx).text_secondary)
        .into_any_element()
}

/// Cards joined into one surface: a setting and those that depend on it, divided by
/// hairlines. A row added with [`CardGroup::row_if`] unfolds downwards from under the row
/// above it when it comes, and folds back up under it when it goes.
#[derive(IntoElement, Default)]
pub struct CardGroup {
    rows: Vec<(SettingsCard, Option<bool>)>,
}

/// The height a folding row is taken to have on the first frame it ever unfolds, before it
/// has been measured (a one-line dependent row is about 61 px); from then on it moves over
/// its own height.
const FOLD_GUESS: f32 = 66.0;

impl CardGroup {
    /// An empty group.
    pub fn new() -> CardGroup {
        CardGroup::default()
    }

    /// Adds a row.
    pub fn row(mut self, card: SettingsCard) -> CardGroup {
        self.rows.push((card, None));
        self
    }

    /// Adds a row that is there only while `shown` (a setting that means nothing while the
    /// switch it hangs from is off); it unfolds and folds rather than appearing at once.
    pub fn row_if(mut self, card: SettingsCard, shown: bool) -> CardGroup {
        self.rows.push((card, Some(shown)));
        self
    }
}

impl RenderOnce for CardGroup {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        // Each folding row's state and height, every frame (a folded row keeps them).
        let mut kept: Vec<(SettingsCard, f32, Option<MeasuredHeight>)> =
            Vec::with_capacity(self.rows.len());
        for (card, shown) in self.rows {
            let Some(shown) = shown else {
                kept.push((card, 1.0, None));
                continue;
            };
            let v: f32 = transition(
                ElementId::from((card.id.clone(), "row-fold")),
                if shown { 1.0_f32 } else { 0.0 },
                fold_glide(shown),
                window,
                cx,
            );
            let v = v.clamp(0.0, 1.0);
            let height = folded_height(&card.id, window, cx);
            if shown || v > 0.001 {
                kept.push((card, v, Some(height)));
            }
        }
        let n = kept.len();
        let any_moving = kept.iter().any(|(_, v, h)| h.is_some() && *v < 1.0);
        if !any_moving {
            let children = kept.into_iter().enumerate().map(|(i, (card, _, height))| {
                let card = card.joint(match (i, n) {
                    (_, 1) => Joint::Alone,
                    (0, _) => Joint::First,
                    (i, n) if i + 1 == n => Joint::Last,
                    _ => Joint::Middle,
                });
                match height {
                    Some(h) => div()
                        .flex_none()
                        .w_full()
                        .on_children_prepainted(measure_height(h))
                        .child(card)
                        .into_any_element(),
                    None => card.into_any_element(),
                }
            });
            return div().flex().flex_col().w_full().children(children);
        }
        let folds: Vec<(f32, f32)> = kept
            .iter()
            .map(|(_, v, h)| {
                let full = h.as_ref().and_then(|h| h.get()).unwrap_or(FOLD_GUESS);
                (*v, full)
            })
            .collect();
        let foot = foot_row(&folds);
        let moving: Vec<bool> = kept
            .iter()
            .map(|(_, v, h)| h.is_some() && *v < 1.0)
            .collect();
        let mut rows: Vec<Option<AnyElement>> = Vec::with_capacity(n);
        for (i, (card, v, height)) in kept.into_iter().enumerate() {
            let card = card.joint(match (i, n) {
                (_, 1) => Joint::Alone,
                (0, _) => Joint::First,
                (i, n) if i + 1 == n => Joint::Last,
                _ => Joint::Middle,
            });
            let card = match foot {
                Some((at, f)) if at == i => card.foot(f),
                _ => card,
            };
            let element = match &height {
                // Moving: at its full height inside its run's clip, its text fading.
                Some(h) if moving[i] => div()
                    .flex_none()
                    .w_full()
                    .opacity(fold_opacity(v))
                    .on_children_prepainted(measure_height(h.clone()))
                    .child(card)
                    .into_any_element(),
                Some(h) => div()
                    .flex_none()
                    .w_full()
                    .on_children_prepainted(measure_height(h.clone()))
                    .child(card)
                    .into_any_element(),
                None => card.into_any_element(),
            };
            rows.push(Some(element));
        }
        let mut children: Vec<AnyElement> = Vec::with_capacity(n);
        for run in runs(&moving) {
            if !moving[run.start] {
                children.extend(rows[run].iter_mut().filter_map(Option::take));
                continue;
            }
            // Rows that move together are clipped as one block, from the top, so the block
            // slides out from under the row above as one drawer (each clipped alone, two
            // rows at once showed two half rows stacked).
            let room: f32 = run.clone().map(|i| folds[i].1 * folds[i].0).sum();
            children.push(
                div()
                    .flex()
                    .flex_col()
                    .justify_end()
                    .w_full()
                    .max_h(px(room))
                    .overflow_hidden()
                    .children(rows[run].iter_mut().filter_map(Option::take))
                    .into_any_element(),
            );
        }
        div().flex().flex_col().w_full().children(children)
    }
}

/// The runs of rows that move (`true`) or rest (`false`) one after the other, in order: each
/// run of moving rows is clipped as one block.
fn runs(moving: &[bool]) -> Vec<std::ops::Range<usize>> {
    let mut out = Vec::new();
    let mut start = 0;
    for i in 1..=moving.len() {
        if i == moving.len() || moving[i] != moving[start] {
            if i > start {
                out.push(start..i);
            }
            start = i;
        }
    }
    out
}

/// The row that keeps a rounded foot while the rows below it unfold or fold, and how much of
/// it (0 to 1), from each shown row's travel and height (`folds`, travel 1 at rest): the
/// last row at rest above the moving rows at the bottom, rounded until they show more than a corner's height
/// together (several fold at once when one switch serves them all).
fn foot_row(folds: &[(f32, f32)]) -> Option<(usize, f32)> {
    let moving = folds.iter().rev().take_while(|(v, _)| *v < 1.0).count();
    let at = folds.len().checked_sub(moving + 1)?;
    if moving == 0 {
        return None;
    }
    let shown: f32 = folds.iter().rev().take(moving).map(|(v, h)| h * v).sum();
    Some((at, (1.0 - shown / CARD_RADIUS).clamp(0.0, 1.0)))
}

/// A section's header above its cards (BodyStrong); `first` right under the page title. It
/// stands in a column whose items are [`CARD_GAP`] apart: 24 above it in all, 6 below.
pub fn section_header(text: impl Into<SharedString>, first: bool, cx: &App) -> AnyElement {
    let p = palette(cx);
    div()
        .pt(px(if first { 0.0 } else { 24.0 - CARD_GAP }))
        .pb(px(6.0))
        .type_body_strong()
        .text_color(p.text)
        .child(text.into())
        .into_any_element()
}

/// The card that opens a page with what matters most on it: a clean WinUI 3 icon badge,
/// a title, a status/description line, and actions.
#[derive(IntoElement)]
pub struct SummaryCard {
    id: ElementId,
    lead: Option<AnyElement>,
    title: SharedString,
    large: bool,
    description: Option<AnyElement>,
    actions: Vec<AnyElement>,
    selector: Option<DebugSelector>,
}

/// A summary card's WinUI 3 lead icon badge: a flat 40-DIP accent-tinted rounded square
/// with a crisp 20-DIP Segoe Fluent glyph in the user's Windows accent colour.
pub fn summary_tile(code: &'static str, cx: &App) -> gpui::Div {
    let p = palette(cx);
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(40.0))
        .rounded(px(CARD_RADIUS))
        .bg(p.accent_soft)
        .border_1()
        .border_color(p.card_stroke)
        .child(glyph(code, 20.0).text_color(p.accent_text))
}

impl SummaryCard {
    /// A summary card titled `title`.
    pub fn new(id: impl Into<ElementId>, title: impl Into<SharedString>) -> SummaryCard {
        SummaryCard {
            id: id.into(),
            lead: None,
            title: title.into(),
            large: false,
            description: None,
            actions: Vec::new(),
            selector: None,
        }
    }

    /// Found by tests under `selector`, its title under `selector` + `-title`.
    pub fn test_selector(mut self, selector: impl Into<SharedString>) -> SummaryCard {
        self.selector = Some(DebugSelector::Text(selector.into()));
        self
    }

    /// Setting test selector (`setting-<key>`), formatted lazily inside `debug_selector`.
    pub(crate) fn setting_selector(mut self, key: &'static str) -> SummaryCard {
        self.selector = Some(DebugSelector::setting(key));
        self
    }

    /// Setting test selector (`setting-<key><suffix>`), formatted lazily inside `debug_selector`.
    pub(crate) fn setting_selector_suffix(
        mut self,
        key: &'static str,
        suffix: &'static str,
    ) -> SummaryCard {
        self.selector = Some(DebugSelector::setting_suffix(key, suffix));
        self
    }

    /// The picture at the left (an icon, a folder, keycaps).
    pub fn lead(mut self, lead: impl IntoElement) -> SummaryCard {
        self.lead = Some(lead.into_any_element());
        self
    }

    /// The title as a wordmark (About's name), bigger.
    pub fn large_title(mut self) -> SummaryCard {
        self.large = true;
        self
    }

    /// The line under the title.
    pub fn description(mut self, d: impl IntoElement) -> SummaryCard {
        self.description = Some(d.into_any_element());
        self
    }
}

impl ParentElement for SummaryCard {
    /// The actions at the right, in order.
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.actions.extend(elements);
    }
}

impl RenderOnce for SummaryCard {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = palette(cx);
        let r = CARD_RADIUS;
        let title_selector = self.selector.clone();
        div()
            .id(self.id)
            .when_some(self.selector, |this, s| {
                this.debug_selector(move || s.format())
            })
            .relative()
            .w_full()
            .min_h(px(88.0))
            .rounded(px(r))
            .overflow_hidden()
            .bg(p.card)
            .border_1()
            .border_color(p.card_stroke)
            .child(
                div()
                    .relative()
                    .flex()
                    .items_center()
                    .gap(px(16.0))
                    .min_h(px(86.0))
                    // 16 from the card's outer edge, its 1 px edge included.
                    .p(px(15.0))
                    .when_some(self.lead, |this, lead| this.child(lead))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .when_some(title_selector, |this, s| {
                                        this.debug_selector(move || s.format_with("-title"))
                                    })
                                    .map(|this| {
                                        if self.large {
                                            this.type_subtitle()
                                        } else {
                                            this.type_card_title()
                                        }
                                    })
                                    .text_color(p.text)
                                    .child(self.title),
                            )
                            .when_some(self.description, |this, d| {
                                this.child(
                                    div().type_caption().text_color(p.text_secondary).child(d),
                                )
                            }),
                    )
                    .when(!self.actions.is_empty(), |this| {
                        this.child(
                            div()
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap(px(8.0))
                                .children(self.actions),
                        )
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use gpui::{
        AppContext as _, Context, IntoElement, KeyDownEvent, KeyUpEvent, Keystroke, Render,
        TestAppContext, VisualTestContext, Window, div, prelude::*,
    };
    use gpui_component::Root;

    use super::{CARD_RADIUS, CardGroup, SettingsCard, foot_row, runs};

    /// Rows that move together make one run, clipped as one block; rows at rest between
    /// them split the runs.
    #[test]
    fn moving_rows_next_to_each_other_fold_as_one_block() {
        assert_eq!(runs(&[false, true, true]), vec![0..1, 1..3]);
        assert_eq!(runs(&[true, false, true]), vec![0..1, 1..2, 2..3]);
        assert_eq!(runs(&[false, false]), vec![0..2]);
        assert!(runs(&[]).is_empty());
    }

    /// A window holding one card that is a link, counting its clicks.
    struct Host(Rc<Cell<u32>>);

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let clicks = Rc::clone(&self.0);
            div().p_4().child(
                SettingsCard::new("link", "A link")
                    .test_selector("link")
                    .on_click(move |_, _, _| clicks.set(clicks.get() + 1)),
            )
        }
    }

    fn draw(cx: &mut VisualTestContext) {
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
    }

    fn press(cx: &mut VisualTestContext, key: &'static str) {
        let keystroke = Keystroke::parse(key).unwrap_or_else(|e| panic!("{key}: {e}"));
        cx.simulate_event(KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        cx.simulate_event(KeyUpEvent { keystroke });
        draw(cx);
    }

    /// A card that is a link is reached with Tab, shows the focus ring, and Enter or Space
    /// clicks it, as a button.
    #[gpui::test]
    fn a_link_card_takes_the_keyboard(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let clicks = Rc::new(Cell::new(0));
        let (_, cx) = {
            let clicks = Rc::clone(&clicks);
            cx.add_window_view(move |window, cx| {
                let host = cx.new(|_| Host(clicks));
                Root::new(host, window, cx)
            })
        };
        draw(cx);
        assert!(
            cx.debug_bounds("link.focus").is_none(),
            "no ring before Tab"
        );
        press(cx, "tab");
        assert!(
            cx.debug_bounds("link.focus").is_some(),
            "the ring after Tab"
        );
        press(cx, "enter");
        press(cx, "space");
        assert_eq!(clicks.get(), 2);
    }

    /// Three rows folding at once under two at rest (the preview and its errors switch, then
    /// style, Do Not Disturb and time): the last row at rest takes the foot, for the height
    /// of all three as measured, and never a row that folds away itself.
    #[test]
    fn the_last_row_at_rest_takes_the_foot_of_every_row_folding_below_it() {
        let rows = [
            (1.0, 61.0),
            (1.0, 61.0),
            (0.01, 61.0),
            (0.01, 82.0),
            (0.01, 61.0),
        ];
        let (at, foot) = foot_row(&rows).unwrap_or((0, 0.0));
        assert_eq!(at, 1);
        assert!(
            (foot - (1.0 - (61.0 + 82.0 + 61.0) * 0.01 / CARD_RADIUS)).abs() < 1e-4,
            "{foot}"
        );
        // One folding row as before; at rest, no foot anywhere.
        let (at, foot) = foot_row(&[(1.0, 61.0), (1.0, 61.0), (0.02, 82.0)]).unwrap_or((0, 0.0));
        assert_eq!(at, 1);
        assert!(
            (foot - (1.0 - 82.0 * 0.02 / CARD_RADIUS)).abs() < 1e-4,
            "{foot}"
        );
        let rest = [(1.0, 61.0), (1.0, 61.0), (1.0, 61.0)];
        assert_eq!(foot_row(&rest).map_or(0.0, |(_, f)| f), 0.0);
    }

    /// A window holding a card group with a parent row and a folding dependent child row.
    struct GroupHost {
        shown: bool,
    }

    impl Render for GroupHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().w(gpui::px(500.0)).p_4().child(
                CardGroup::new()
                    .row(SettingsCard::new("parent", "Parent").test_selector("parent"))
                    .row_if(
                        SettingsCard::new("child", "Child")
                            .dependent()
                            .test_selector("child"),
                        self.shown,
                    ),
            )
        }
    }

    /// Dependent cards paint a 1 px hairline guide at 33 px from the inner left edge, spanning
    /// the row height, and fold cleanly inside a `CardGroup`; parent cards paint no guide.
    #[gpui::test]
    fn dependent_card_renders_hairline_guide_in_group_and_fold(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let mut host_entity = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let host = cx.new(|_| GroupHost { shown: true });
            host_entity = Some(host.clone());
            Root::new(host, window, cx)
        });
        draw(cx);
        assert!(
            cx.debug_bounds("parent.guide").is_none(),
            "parent row has no child guide"
        );
        let card = cx
            .debug_bounds("child")
            .unwrap_or_else(|| panic!("child card rendered"));
        let guide = cx
            .debug_bounds("child.guide")
            .unwrap_or_else(|| panic!("child guide rendered"));
        assert!(
            (f32::from(guide.size.width) - 1.0).abs() < 0.01,
            "{guide:?}"
        );
        // 1 px left border + 33 px offset.
        let offset = f32::from(guide.origin.x - card.origin.x);
        assert!((offset - 34.0).abs() <= 1.0, "offset={offset}");
        assert!(f32::from(guide.size.height) >= 40.0, "{guide:?}");

        // Toggling fold off and back on renders cleanly.
        if let Some(host) = host_entity {
            cx.update(|_, cx| {
                host.update(cx, |h, cx| {
                    h.shown = false;
                    cx.notify();
                })
            });
            draw(cx);
            cx.update(|_, cx| {
                host.update(cx, |h, cx| {
                    h.shown = true;
                    cx.notify();
                })
            });
            draw(cx);
            assert!(cx.debug_bounds("child.guide").is_some());
        }
    }
}
