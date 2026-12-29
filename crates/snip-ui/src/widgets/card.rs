//! Cards, as Windows 11 Settings (WinUI 3) lays out a page: one row per setting (68 px, a
//! 20 px glyph at x = 18, a title at x = 58, a one-line description and the control on the
//! right), 4 px corners (`ControlCornerRadius`) and a 1 px `CardStrokeColorDefault` border;
//! cards stand 4 px apart, or join into one group where settings depend on each other, the
//! dependent rows aligned to x = 58 below their switch (and folding away under it where they
//! mean nothing while it is off). Section headers name groups of cards. A [`SummaryCard`] opens
//! a page with what matters most on it: a clean flat card with a native 28 px glyph and
//! `SubtitleTextBlock` title.

use std::rc::Rc;
use std::time::Duration;

use crate::theme::{TypeRamp as _, palette};
use crate::widgets::DebugSelector;
use crate::widgets::a11y::A11yExt as _;
use crate::widgets::controls::{focus_ring, keyed_focus, shows_focus};
use crate::widgets::icon::glyph;
use crate::widgets::motion::{
    FAST, HOVER_FADE, InlineReveal, MeasuredHeight, Transition, decelerate, fade_in_on_change,
    faded, fold_glide, fold_opacity, folded_height, hover_state, kept, measure_height, mix,
    set_hover, transition,
};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, ClickEvent, ElementId, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement, RenderOnce, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    Window, accesskit::Live, div, px,
};

/// The space between cards.
pub const CARD_GAP: f32 = 4.0;
/// The space between the controls at a card's end (and an [`InlineReveal`]'s default,
/// which it gives back while folded).
///
/// [`InlineReveal`]: crate::widgets::motion::InlineReveal
pub const CONTROLS_GAP: f32 = 8.0;
/// A card's corners (WinUI 3 `ControlCornerRadius`).
pub const CARD_RADIUS: f32 = 4.0;
/// Left padding inside a normal `SettingsCard`'s 1 px left border (`1 + 15 = 16` outer inset).
const CARD_PL: f32 = 15.0;
/// Leading icon horizontal margin (`16 + 2 = 18` outer left) and glyph box width (`20×20`).
const CARD_ICON_ML: f32 = 2.0;
const CARD_ICON_SIZE: f32 = 20.0;
/// Action chevron for link cards (Segoe Fluent Icons `ChevronRightMed`, `SettingsCard` `ActionIcon`).
const CHEVRON_RIGHT_ACTION: &str = "\u{E974}";

/// Test lookup of a summary card's tile in [`HeroState::Active`] (accent-tinted).
pub const SUMMARY_TILE_ACTIVE_SELECTOR: &str = "summary-tile-active";
/// Test lookup of a summary card's tile in any other [`HeroState`] (quiet, neutral).
pub const SUMMARY_TILE_MUTED_SELECTOR: &str = "summary-tile-muted";
/// Test lookup of the segment at the start of a summary card's status line (a state's
/// glyph and its words), present while it shows.
pub const SUMMARY_SEGMENT_SELECTOR: &str = "summary-segment";

/// Where what a settings page opens with stands, one look on every page: `Active` keeps the
/// accent tile; the others use the quiet tile, and the state is said once in words (in the
/// title or the line, or in a short segment at the start of the line), with a glyph for
/// `Paused` and `Attention`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HeroState {
    /// Working as set.
    #[default]
    Active,
    /// Turned off by a setting.
    Off,
    /// Paused for now.
    Paused,
    /// Not working although it should: something needs a look.
    Attention,
}

impl HeroState {
    /// The 12-DIP glyph at the start of the status line, and whether it is in `p.warn`.
    fn glyph(self) -> Option<(&'static str, bool)> {
        match self {
            HeroState::Active | HeroState::Off => None,
            HeroState::Paused => Some((glyph::PAUSE, false)),
            HeroState::Attention => Some((glyph::WARNING, true)),
        }
    }
}

/// What a summary card showed last, kept across frames.
struct HeroMemory {
    /// The state last known; `None` before any.
    state: Option<HeroState>,
    title: SharedString,
    /// The line's words, when the card was given them ([`SummaryCard::line_text`]).
    line: Option<SharedString>,
    /// How often the title or the line changed: the cross-fade runs towards this count.
    swaps: usize,
    /// The title and the line the last change replaced (`None` where that part stayed),
    /// fading out over the new ones.
    title_before: Option<SharedString>,
    line_before: Option<SharedString>,
}

/// The segment at the start of a status line: a state's glyph and the words of a reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Segment {
    glyph: Option<(&'static str, bool)>,
    reason: Option<&'static str>,
}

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
    description_link: Option<AnyElement>,
    fresh: Option<SharedString>,
    wrap: bool,
    wrap_narrow: bool,
    tnum: bool,
    controls: Vec<AnyElement>,
    child: bool,
    lower: bool,
    compact: bool,
    title_element: Option<AnyElement>,
    /// `None` when `.disabled(...)` was never called on this card (fast-paths settled text
    /// colours without allocating a keyed `"greyed"` transition entity).
    disabled: Option<bool>,
    joint: Joint,
    /// How round its bottom corners are while it is not the last row (0 to 1): the row
    /// above a last row that unfolds or folds hands its rounded foot over gradually.
    foot: f32,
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
            description_link: None,
            fresh: None,
            wrap: false,
            wrap_narrow: false,
            tnum: false,
            controls: Vec::new(),
            child: false,
            lower: false,
            compact: false,
            title_element: None,
            disabled: None,
            joint: Joint::Alone,
            foot: 0.0,
            selector: None,
            on_click: None,
        }
    }

    /// Its glyph, at the left ([`crate::widgets::icon::glyph`]'s code points).
    pub fn icon(mut self, code: &'static str) -> SettingsCard {
        self.icon = Some(code);
        self
    }

    /// The line under the title. Fixed rows use an ellipsis if space runs out.
    pub fn description(mut self, text: impl Into<SharedString>) -> SettingsCard {
        self.description = Some(text.into());
        self
    }

    /// A link after the description, past a middle dot
    /// ([`crate::widgets::controls::TextLink`]).
    pub fn description_link(mut self, link: impl IntoElement) -> SettingsCard {
        self.description_link = Some(link.into_any_element());
        self
    }

    /// Fades its words and controls in whenever `content`, which names what they say,
    /// changes: for a row that tells a state.
    pub fn fresh(mut self, content: impl Into<SharedString>) -> SettingsCard {
        self.fresh = Some(content.into());
        self
    }

    /// Lets the description wrap: for data (a list of languages) and what must be read whole
    /// (going online), not for other wording.
    pub fn wrap_description(mut self) -> SettingsCard {
        self.wrap = true;
        self
    }

    /// Lets descriptions wrap and moves controls below the header when the card is narrow
    /// (matching WinUI Toolkit `SettingsCardWrapThreshold`).
    pub fn wrap_narrow(mut self) -> SettingsCard {
        self.wrap_narrow = true;
        self
    }

    /// Uses tabular numerals (`tnum`) for digits inside this card's text and controls.
    pub fn tnum(mut self) -> SettingsCard {
        self.tnum = true;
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

    /// A setting of its own under the card it goes with, with its own glyph: a dependent
    /// row's fill, a card's size.
    pub fn lower(mut self) -> SettingsCard {
        self.lower = true;
        self
    }

    /// Greyed: its text dims and it takes no hover.
    pub fn disabled(mut self, disabled: bool) -> SettingsCard {
        self.disabled = Some(disabled);
        self
    }

    /// Found by tests under `selector`.
    pub fn test_selector(mut self, selector: impl Into<SharedString>) -> SettingsCard {
        self.selector = Some(DebugSelector::Text(selector.into()));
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

#[allow(clippy::too_many_arguments)]
fn card_words(
    _id: impl Into<ElementId>,
    title_text: SharedString,
    description: Option<SharedString>,
    description_link: Option<AnyElement>,
    title_element: Option<AnyElement>,
    told: bool,
    link: bool,
    wrap: bool,
    wrap_narrow: bool,
    fresh: f32,
    title_selector: Option<DebugSelector>,
    title_colour: gpui::Hsla,
    secondary_colour: gpui::Hsla,
) -> impl gpui::Element {
    let state = told.then(|| match &description {
        Some(d) if !d.is_empty() => format!("{title_text}. {d}").into(),
        _ => title_text.clone(),
    });
    let plain_label = (!told && !link).then(|| {
        let desc = description.as_ref().filter(|d| !d.is_empty()).cloned();
        (title_text.clone(), desc)
    });
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .when(fresh < 1.0, |this| this.opacity(fresh))
        .id("words")
        .when_some(state, |this, state: SharedString| {
            this.role(Role::Status).aria_label(state)
        })
        .when_some(plain_label, |this, (label, desc)| {
            this.role(Role::Label)
                .aria_label(label)
                .when_some(desc, |this, d| this.aria_description(d))
        })
        .map(|this| match title_element {
            Some(element) => this.child(element),
            None => this.child(
                div()
                    .type_body()
                    .text_color(title_colour)
                    .when_some(title_selector, |this, s| {
                        this.debug_selector(move || s.format_with(".title"))
                    })
                    .child(title_text),
            ),
        })
        .when_some(description, |this, d| {
            this.child(
                div()
                    .type_caption()
                    .when(wrap, |this| this.line_height(px(17.0)))
                    .text_color(secondary_colour)
                    // Not cut off beside a link: its focus ring lies outside.
                    .when(
                        !wrap && !wrap_narrow && description_link.is_none(),
                        |this| this.truncate(),
                    )
                    .map(|this| match description_link {
                        None => this.child(d),
                        Some(link) => this
                            .flex()
                            .gap(px(3.0))
                            .when(!d.is_empty(), |this| this.child(d).child("\u{b7}"))
                            .child(link),
                    }),
            )
        })
        .a11y_live_if(told.then_some(Live::Polite))
}

impl RenderOnce for SettingsCard {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = palette(cx);
        let r = px(CARD_RADIUS);
        let (disabled, title, secondary) = match self.disabled {
            Some(disabled) => {
                // Greyed text fades in and out (167 ms, decelerate).
                let grey: f32 = transition(
                    ElementId::from((self.id.clone(), "greyed")),
                    if disabled { 1.0_f32 } else { 0.0 },
                    Transition::new(FAST).easing(decelerate()),
                    window,
                    cx,
                );
                (
                    disabled,
                    mix(p.text, p.text_disabled, grey),
                    mix(p.text_secondary, p.text_disabled, grey),
                )
            }
            None => (false, p.text, p.text_secondary),
        };
        let joint = self.joint;
        let first = matches!(joint, Joint::Alone | Joint::First);
        let last = matches!(joint, Joint::Alone | Joint::Last);
        let base_fill = if self.child || self.lower {
            p.card_child
        } else {
            p.card
        };
        let link = self.on_click.is_some();
        // A live link card is a tab stop; its ring shows at once, as every focus ring.
        let focus = (link && !disabled).then(|| keyed_focus(&self.id, window, cx));
        let show_ring = focus.as_ref().is_some_and(|f| shows_focus(f, window));
        let name = self.title.clone();
        let ring_selector = show_ring.then(|| self.selector.clone()).flatten();
        let icon_selector = self.selector.clone();
        let title_selector = self.selector.clone();
        let controls_selector = self.selector.clone();
        // Authentic WinUI 3 SettingsCard: only clickable/link cards respond to hover.
        let (hover, hovered, fill) = if link {
            let hover = hover_state(&self.id, window, cx);
            let hovered = *hover.read(cx) && !disabled;
            let fill = faded(
                &self.id,
                "card-fill",
                if hovered { p.card_hover } else { base_fill },
                window,
                cx,
            );
            (Some(hover), hovered, fill)
        } else {
            (None, false, base_fill)
        };
        let (title, secondary) = if p.high_contrast && hovered {
            (p.on_accent, p.on_accent)
        } else {
            (title, secondary)
        };
        // Account for the 1 px outer border so outer-edge spacing matches native WinUI 3
        // SettingsExpander metrics: normal card = 16 px padding, min_h 68; child row =
        // (58, 12, 16, 12), min_h 56.
        let (pt_px, pb_px) = match (self.compact, self.child) {
            (true, _) => (if first { 9.0 } else { 10.0 }, 9.0),
            (false, true) => (if first { 11.0 } else { 12.0 }, 11.0),
            (false, false) => (if first { 15.0 } else { 16.0 }, 15.0),
        };
        let told = self.fresh.is_some();
        let fresh = self.fresh.map_or(1.0, |content| {
            fade_in_on_change(self.id.clone(), content, window, cx)
        });
        let link_after = self.description_link;
        let link_desc = link
            .then(|| self.description.as_ref().filter(|d| !d.is_empty()).cloned())
            .flatten();
        let words = card_words(
            self.id.clone(),
            self.title,
            self.description,
            link_after,
            self.title_element,
            told,
            link,
            self.wrap,
            self.wrap_narrow,
            fresh,
            title_selector,
            title,
            secondary,
        );
        let header = div()
            .flex()
            .items_center()
            .flex_1()
            .min_w(px(if self.wrap_narrow { 240.0 } else { 0.0 }))
            .when_some(self.icon, |this, code| {
                this.child(
                    div()
                        .flex_none()
                        .ml(px(CARD_ICON_ML))
                        .mr(px(20.0))
                        .when_some(icon_selector, |this, s| {
                            this.debug_selector(move || s.format_with(".icon"))
                        })
                        .child(glyph(code, CARD_ICON_SIZE).text_color(title)),
                )
            })
            .child(words);
        div()
            .id(self.id)
            .relative()
            .flex()
            .items_center()
            .when(self.wrap_narrow, |this| {
                this.flex_wrap().gap_x(px(16.0)).gap_y(px(10.0))
            })
            .when(!self.wrap_narrow, |this| this.gap(px(16.0)))
            .when(self.tnum, |this| this.tnum())
            .w_full()
            .min_h(px(match (self.compact, self.child) {
                (true, _) => 40.0,
                (false, true) => 56.0,
                (false, false) => 68.0,
            }))
            .pt(px(pt_px))
            .pb(px(pb_px))
            .pr(px(15.0))
            .pl(px(if self.child { 57.0 } else { CARD_PL }))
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
                this.active(move |s| {
                    let s = s.bg(p.card_pressed);
                    if p.high_contrast {
                        s.text_color(p.on_accent)
                    } else {
                        s
                    }
                })
            })
            .when_some(self.on_click.filter(|_| !disabled), |this, f| {
                this.cursor_pointer()
                    .on_click(move |e, window, cx| f(e, window, cx))
            })
            .when(link, |this| {
                this.role(Role::Button)
                    .aria_label(name)
                    .when_some(link_desc, |this, d| this.aria_description(d))
            })
            .when_some(focus, |this, focus| this.track_focus(&focus.tab_stop(true)))
            .child(header)
            .when(!self.controls.is_empty(), |this| {
                this.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(CONTROLS_GAP))
                        .when(fresh < 1.0, |this| this.opacity(fresh))
                        .when_some(controls_selector, |this, s| {
                            this.debug_selector(move || s.format_with(".controls"))
                        })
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
            .a11y_disabled(link && disabled)
    }
}

/// The chevron at the right of a card that leads somewhere (`ChevronRightMed`, 13 px,
/// 14 px left margin, matching WinUI Toolkit `SettingsCard` `ActionIcon`).
pub fn chevron(cx: &App) -> AnyElement {
    div()
        .flex_none()
        .ml(px(14.0))
        .child(glyph(CHEVRON_RIGHT_ACTION, 13.0).text_color(palette(cx).text_secondary))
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
/// has been measured (a dependent row is 56–60 px); from then on it moves over its own height.
const FOLD_GUESS: f32 = 56.0;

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
/// stands in a column whose items are [`CARD_GAP`] apart: 30 above it in all, 6 below, and
/// 1 from the left edge (WinUI 3 Gallery `1,30,0,6`).
pub fn section_header(text: impl Into<SharedString>, first: bool, cx: &App) -> AnyElement {
    section_header_el(text.into(), first, cx).into_any_element()
}

fn section_header_el(text: SharedString, first: bool, cx: &App) -> impl gpui::Element {
    let p = palette(cx);
    let id = ElementId::from(SharedString::from(format!("section-header:{text}")));
    div()
        .id(id)
        .role(Role::Heading)
        .aria_level(2)
        .aria_label(text.clone())
        .pt(px(if first { 0.0 } else { 30.0 - CARD_GAP }))
        .pb(px(6.0 - CARD_GAP))
        .pl(px(1.0))
        .type_body_strong()
        .text_color(p.text)
        .child(text)
}

/// The card that opens a page with what matters most on it: a native plain Segoe Fluent
/// glyph tile (or app icon), a `SubtitleTextBlock` title, a status/description line, and actions.
#[derive(IntoElement)]
pub struct SummaryCard {
    id: ElementId,
    lead: Option<AnyElement>,
    tile: Option<&'static str>,
    /// `None`: not known yet, the card keeps the last state it showed.
    state: Option<HeroState>,
    reason: Option<&'static str>,
    title: SharedString,
    description: Option<AnyElement>,
    /// The description's words, so that a change cross-fades from the old ones.
    line: Option<SharedString>,
    actions: Vec<AnyElement>,
    selector: Option<DebugSelector>,
}

/// A summary card's 40×40 lead tile with a 20-DIP glyph: `p.accent_soft` / `p.accent_text`
/// while `active`, `p.quiet` / `p.text_secondary` otherwise, the two mixed by `v` as it fades.
fn hero_tile(code: &'static str, active: bool, v: f32, cx: &App) -> gpui::Div {
    let p = palette(cx);
    let selector = if active {
        SUMMARY_TILE_ACTIVE_SELECTOR
    } else {
        SUMMARY_TILE_MUTED_SELECTOR
    };
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(40.0))
        .rounded(px(CARD_RADIUS))
        .bg(mix(p.quiet, p.accent_soft, v))
        .border_1()
        .border_color(p.card_stroke)
        .debug_selector(move || selector.into())
        .child(glyph(code, 20.0).text_color(mix(p.text_secondary, p.accent_text, v)))
}

impl SummaryCard {
    /// A summary card titled `title`.
    pub fn new(id: impl Into<ElementId>, title: impl Into<SharedString>) -> SummaryCard {
        SummaryCard {
            id: id.into(),
            lead: None,
            tile: None,
            state: Some(HeroState::Active),
            reason: None,
            title: title.into(),
            description: None,
            line: None,
            actions: Vec::new(),
            selector: None,
        }
    }

    /// Found by tests under `selector`, its title under `selector` + `-title` (and the title
    /// it replaced, while that fades out, under `selector` + `-title-before`).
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

    /// A picture of its own at the left instead of a tile (About's app icon).
    pub fn lead(mut self, lead: impl IntoElement) -> SummaryCard {
        self.lead = Some(lead.into_any_element());
        self
    }

    /// The tile at the left, with the glyph `code`, tinted by [`SummaryCard::state`].
    pub fn tile(mut self, code: &'static str) -> SummaryCard {
        self.tile = Some(code);
        self
    }

    /// Where the page stands (`Active` by default); `None` while it is not known yet, which
    /// keeps the state last shown.
    pub fn state(mut self, state: impl Into<Option<HeroState>>) -> SummaryCard {
        self.state = state.into();
        self
    }

    /// The words that say why, where neither the title nor the line already says it
    /// ("Auto-save is off"): they unfold at the start of the line.
    pub fn status(mut self, reason: Option<&'static str>) -> SummaryCard {
        self.reason = reason;
        self
    }

    /// Compatibility builder: every summary card now uses `SubtitleTextBlock` (20/28 SemiBold).
    pub fn large_title(self) -> SummaryCard {
        self
    }

    /// The line under the title.
    pub fn description(mut self, d: impl IntoElement) -> SummaryCard {
        self.description = Some(d.into_any_element());
        self
    }

    /// The words the description shows: when they change, the old ones fade out over the
    /// new ones as they fade in (83 ms, decelerate), as the title does.
    pub fn line_text(mut self, text: impl Into<SharedString>) -> SummaryCard {
        self.line = Some(text.into());
        self
    }
}

impl ParentElement for SummaryCard {
    /// The actions at the right, in order.
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.actions.extend(elements);
    }
}

/// The segment's words and glyph, as they stand at the start of the status line.
fn segment(seg: Segment, cx: &App) -> gpui::Div {
    let p = palette(cx);
    div()
        .flex()
        .flex_none()
        .items_center()
        .whitespace_nowrap()
        .debug_selector(|| SUMMARY_SEGMENT_SELECTOR.into())
        .when_some(seg.glyph, |this, (code, warn)| {
            this.child(glyph(code, 12.0).mr(px(4.0)).text_color(if warn {
                p.warn
            } else {
                p.text_secondary
            }))
        })
        .when_some(seg.reason, |this, reason| {
            this.child(div().font_weight(FontWeight::SEMIBOLD).child(reason))
                .child(
                    div()
                        .mx(px(4.0))
                        .text_color(p.text_tertiary)
                        .child("\u{b7}"),
                )
        })
}

impl RenderOnce for SummaryCard {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = palette(cx);
        let r = CARD_RADIUS;
        let title_selector = self.selector.clone();
        let actions_selector = self.selector.clone();
        // Not known yet: the card holds what it showed last (Active before anything).
        // What the card showed last: the state last known (not known yet keeps it), and the
        // title with how often it changed. The first state known after an unknown one lands
        // at once, as a first frame does (Core's first answer).
        let memory =
            window.use_keyed_state(ElementId::from((self.id.clone(), "hero")), cx, |_, _| {
                HeroMemory {
                    state: self.state,
                    title: self.title.clone(),
                    line: self.line.clone(),
                    swaps: 0,
                    title_before: None,
                    line_before: None,
                }
            });
        let (last_state, title_changed, line_changed) = {
            let last = memory.read(cx);
            (
                last.state,
                last.title != self.title,
                self.line.is_some() && last.line != self.line,
            )
        };
        let first_known = last_state.is_none() && self.state.is_some();
        let known = self.state.or(last_state);
        if known != last_state || title_changed || line_changed {
            let title = self.title.clone();
            let line = self.line.clone();
            memory.update(cx, |m, _| {
                m.state = known;
                if (title_changed || line_changed) && !first_known {
                    m.swaps += 1;
                    m.title_before = title_changed.then(|| m.title.clone());
                    m.line_before = if line_changed { m.line.clone() } else { None };
                }
                m.title = title;
                if line_changed {
                    m.line = line;
                }
            });
        }
        // A changed title and line cross-fade, the old over the new (83 ms, decelerate):
        // `swap` runs from 0 to 1 as the fade does, 1 at rest (and at once without
        // animations); the first ones are there at once.
        let (swaps, title_before, line_before) = {
            let m = memory.read(cx);
            (m.swaps, m.title_before.clone(), m.line_before.clone())
        };
        let towards: f32 = transition(
            ElementId::from((self.id.clone(), "hero-swap")),
            swaps as f32,
            Transition::new(HOVER_FADE).easing(decelerate()),
            window,
            cx,
        );
        let swap = (1.0 - (swaps as f32 - towards)).clamp(0.0, 1.0);
        let crossing = swap < 1.0;
        let state = known.unwrap_or_default();
        let lead = match (self.lead, self.tile) {
            (Some(lead), _) => Some(lead),
            (None, Some(code)) => {
                let active = state == HeroState::Active;
                // The tile's fill and glyph fade between accent and quiet (167 ms, decelerate).
                let v: f32 = transition(
                    ElementId::from((self.id.clone(), "hero-tile")),
                    if active { 1.0_f32 } else { 0.0 },
                    Transition::new(if first_known { Duration::ZERO } else { FAST })
                        .easing(decelerate()),
                    window,
                    cx,
                );
                Some(hero_tile(code, active, v.clamp(0.0, 1.0), cx).into_any_element())
            }
            (None, None) => None,
        };
        // The segment: the state's glyph and the reason, kept while it folds away.
        let seg = Segment {
            glyph: state.glyph(),
            reason: self.reason,
        };
        let seg_now = (seg.glyph.is_some() || seg.reason.is_some()).then_some(seg);
        let shown = seg_now.is_some();
        let seg_id = ElementId::from((self.id.clone(), "status"));
        let seg_kept = kept(&seg_id, seg_now, window, cx);
        let before_selector = title_selector.clone();
        let summary_id = self.id.clone();
        let heading_text = self.title.clone();
        let spoken_status: Option<SharedString> = match (self.reason, &self.line) {
            (Some(r), Some(l)) if !l.is_empty() => Some(format!("{r}. {l}").into()),
            (Some(r), _) => Some(SharedString::new_static(r)),
            (None, Some(l)) if !l.is_empty() => Some(l.clone()),
            _ => None,
        };
        let title = div()
            .id(ElementId::from((summary_id.clone(), "title")))
            .role(Role::Heading)
            .aria_level(2)
            .aria_label(heading_text)
            .when_some(title_selector, |this, s| {
                this.debug_selector(move || s.format_with("-title"))
            })
            .type_subtitle()
            .text_color(p.text)
            .child(self.title);
        let title = match title_before.filter(|_| crossing) {
            Some(before) => div()
                .relative()
                .child(title.opacity(swap))
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .when_some(before_selector, |this, s| {
                            this.debug_selector(move || s.format_with("-title-before"))
                        })
                        .type_subtitle()
                        .text_color(p.text)
                        .opacity(1.0 - swap)
                        .child(before),
                )
                .into_any_element(),
            None => title.into_any_element(),
        };
        let line_before = line_before.filter(|_| crossing);
        let line = (self.description.is_some() || seg_kept.is_some()).then(|| {
            let live = spoken_status.is_some().then_some(Live::Polite);
            div()
                .id(ElementId::from((summary_id, "line")))
                .flex()
                .items_center()
                .min_w_0()
                .type_caption()
                .text_color(p.text_secondary)
                .when_some(spoken_status, |this, s| {
                    this.role(Role::Status).aria_label(s)
                })
                .when_some(seg_kept, |this, seg| {
                    this.child(
                        InlineReveal::new(seg_id, shown, segment(seg, cx))
                            .size(200.0, 16.0)
                            .natural_width(200.0)
                            .gap(0.0)
                            .snap(first_known),
                    )
                })
                .when_some(self.description, |this, d| {
                    this.child(div().flex_1().min_w_0().map(|this| {
                        match line_before {
                            Some(before) => {
                                this.relative().child(div().opacity(swap).child(d)).child(
                                    div()
                                        .absolute()
                                        .top_0()
                                        .left_0()
                                        .right_0()
                                        .truncate()
                                        .opacity(1.0 - swap)
                                        .child(before),
                                )
                            }
                            None => this.child(d),
                        }
                    }))
                })
                .a11y_live_if(live)
        });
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
                    .flex_wrap()
                    .items_center()
                    .gap_x(px(16.0))
                    .gap_y(px(12.0))
                    .min_h(px(86.0))
                    // 16 from the card's outer edge, its 1 px edge included.
                    .p(px(15.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(16.0))
                            .flex_1()
                            .min_w(px(260.0))
                            .when_some(lead, |this, lead| this.child(lead))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .child(title)
                                    .when_some(line, |this, line| this.child(line)),
                            ),
                    )
                    .when(!self.actions.is_empty(), |this| {
                        this.child(
                            div()
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap(px(CONTROLS_GAP))
                                .when_some(actions_selector, |this, s| {
                                    this.debug_selector(move || s.format_with("-actions"))
                                })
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
        Context, IntoElement, KeyDownEvent, KeyUpEvent, Keystroke, Render, TestAppContext,
        VisualTestContext, Window, div, prelude::*,
    };

    use super::{
        CARD_GAP, CARD_RADIUS, CardGroup, HeroState, SUMMARY_SEGMENT_SELECTOR,
        SUMMARY_TILE_ACTIVE_SELECTOR, SUMMARY_TILE_MUTED_SELECTOR, SettingsCard, SummaryCard,
        foot_row, runs, section_header,
    };
    use crate::widgets::controls::{ButtonKind, PushButton};
    use crate::widgets::draw;
    use crate::widgets::icon::glyph;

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

    /// Two cards with the same control; the second also holds two folded reveals after it,
    /// as an unset shortcut's row does (Cancel and Reset slots).
    struct FoldHost;

    impl Render for FoldHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let control = |id: &'static str| {
                div()
                    .debug_selector(move || id.to_owned())
                    .w(gpui::px(120.0))
                    .h(gpui::px(32.0))
            };
            div()
                .w(gpui::px(600.0))
                .flex()
                .flex_col()
                .child(SettingsCard::new("plain-row", "Plain").child(control("plain.ctl")))
                .child(
                    SettingsCard::new("folded-row", "Folded")
                        .child(control("folded.ctl"))
                        .child(crate::widgets::motion::InlineReveal::new(
                            "folded.a",
                            false,
                            div(),
                        ))
                        .child(crate::widgets::motion::InlineReveal::new(
                            "folded.b",
                            false,
                            div(),
                        )),
                )
        }
    }

    /// Folded reveals give back exactly the card's control gap, so a control keeps the
    /// same right edge whether or not folded slots follow it.
    #[gpui::test]
    fn folded_reveals_keep_controls_on_the_card_edge(cx: &mut TestAppContext) {
        let (_host, cx) = cx.add_window_view(|_, _| FoldHost);
        draw(cx);
        let plain = cx.debug_bounds("plain.ctl").expect("plain control drawn");
        let folded = cx.debug_bounds("folded.ctl").expect("folded control drawn");
        assert!(
            (f32::from(plain.right()) - f32::from(folded.right())).abs() < 0.01,
            "plain right {:?}, folded right {:?}",
            plain.right(),
            folded.right()
        );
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
        cx.update(crate::app::init_keyboard);
        let clicks = Rc::new(Cell::new(0));
        let (_, cx) = {
            let clicks = Rc::clone(&clicks);
            cx.add_window_view(move |_, _| Host(clicks))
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

    /// A window holding a card group with an icon parent row, a no-icon card, a folding
    /// dependent child row, a section header, and a summary card.
    struct GroupHost {
        shown: bool,
        width: f32,
        hyperlink_clicks: Rc<Cell<u32>>,
    }

    impl Render for GroupHost {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let clicks = Rc::clone(&self.hyperlink_clicks);
            div()
                .flex()
                .flex_col()
                .gap(gpui::px(CARD_GAP))
                .w(gpui::px(self.width))
                .p_4()
                .child(
                    SummaryCard::new("sum", "Screenshot shortcut")
                        .tile(glyph::KEYBOARD)
                        .test_selector("sum")
                        .child(div().w(gpui::px(220.0)).h(gpui::px(32.0))),
                )
                .child(
                    CardGroup::new()
                        .row(
                            SettingsCard::new("parent", "Parent")
                                .icon(glyph::SETTINGS)
                                .test_selector("parent"),
                        )
                        .row_if(
                            SettingsCard::new("child", "Child")
                                .dependent()
                                .test_selector("child"),
                            self.shown,
                        ),
                )
                .child(section_header("Section", false, cx))
                .child(SettingsCard::new("plain", "Plain").test_selector("plain"))
                .child(
                    SettingsCard::new("wrapped", "Shortcut row")
                        .icon(glyph::KEYBOARD)
                        .wrap_narrow()
                        .test_selector("wrapped")
                        .child(div().w(gpui::px(220.0)).h(gpui::px(32.0))),
                )
                .child(
                    PushButton::new("hlink")
                        .kind(ButtonKind::Hyperlink)
                        .label("Reset all shortcuts")
                        .test_selector("hlink")
                        .on_click(move |_, _, _| clicks.set(clicks.get() + 1)),
                )
        }
    }

    /// WinUI 3's `SettingsCard` geometry: a parent's icon at x = 18 and title at 58, a card
    /// without an icon at 16, a dependent row's title at 58 and 56 high; a section header has
    /// 30 above and 6 below; the summary card's and a `wrap_narrow` card's controls stand
    /// beside the title when wide and below it when narrow. A hyperlink button takes the
    /// keyboard.
    #[gpui::test]
    fn native_winui_card_geometry_section_header_wrap_and_hyperlink(cx: &mut TestAppContext) {
        cx.update(crate::app::init_keyboard);
        let clicks = Rc::new(Cell::new(0));
        let clicks_for_host = Rc::clone(&clicks);
        let (host, cx) = cx.add_window_view(|_, _| GroupHost {
            shown: true,
            width: 600.0,
            hyperlink_clicks: clicks_for_host,
        });
        draw(cx);
        let at = |cx: &mut VisualTestContext, name: &'static str| {
            cx.debug_bounds(name).unwrap_or_else(|| panic!("no {name}"))
        };
        let inset = |cx: &mut VisualTestContext, card, inner| {
            f32::from(at(cx, inner).left() - at(cx, card).left())
        };
        for (card, inner, x) in [
            ("parent", "parent.icon", 18.0),
            ("parent", "parent.title", 58.0),
            ("child", "child.title", 58.0),
            ("plain", "plain.title", 16.0),
            ("sum", "sum-title", 72.0),
        ] {
            let got = inset(cx, card, inner);
            assert!((got - x).abs() < 0.01, "{inner} at {got}, not {x}");
        }
        for (card, height) in [("parent", 68.0), ("child", 56.0)] {
            let got = f32::from(at(cx, card).size.height);
            assert!((got - height).abs() < 0.01, "{card} is {got} high");
        }
        // 30 above (a gap of 4 and 26), a line of 20, 6 below (2 and a gap of 4).
        let section = f32::from(at(cx, "plain").top() - at(cx, "child").bottom());
        assert!((section - 56.0).abs() < 0.5, "section header: {section}");

        let pairs = [
            ("sum-title", "sum-actions"),
            ("wrapped.title", "wrapped.controls"),
        ];
        for (title, controls) in pairs {
            assert!(
                at(cx, controls).top() < at(cx, title).bottom(),
                "wide: {controls} beside {title}"
            );
        }
        let set = |cx: &mut VisualTestContext, width, shown| {
            host.update(cx, |h, cx| {
                (h.width, h.shown) = (width, shown);
                cx.notify();
            });
            draw(cx);
        };
        set(cx, 450.0, true);
        for (title, controls) in pairs {
            assert!(
                at(cx, controls).top() >= at(cx, title).bottom(),
                "narrow: {controls} below {title}"
            );
        }
        // A dependent row folded away and back.
        set(cx, 450.0, false);
        set(cx, 450.0, true);
        at(cx, "child");

        press(cx, "tab");
        press(cx, "enter");
        press(cx, "space");
        assert_eq!(clicks.get(), 2);
    }

    struct DisabledCardHost {
        disabled: bool,
    }

    impl Render for DisabledCardHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .p_4()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    SettingsCard::new("settled-card", "Always enabled")
                        .description("Never calls .disabled(...)")
                        .test_selector("settled-card"),
                )
                .child(
                    SettingsCard::new("toggle-card", "Toggleable")
                        .description("Calls .disabled(bool)")
                        .disabled(self.disabled)
                        .test_selector("toggle-card"),
                )
        }
    }

    /// Plain cards (without `.disabled(...)`) settle immediately with zero animation frames,
    /// while cards using `.disabled(bool)` still run their greyed fade cleanly when toggled.
    #[gpui::test]
    fn settled_card_fast_path_and_disabled_fade(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(false));
        let (host, cx) = cx.add_window_view(|_, _| DisabledCardHost { disabled: false });
        let host_entity = Some(host);
        draw(cx);
        assert!(cx.debug_bounds("settled-card").is_some());
        assert!(cx.debug_bounds("toggle-card").is_some());
        assert_eq!(
            cx.update(|window, cx| window.simulate_next_frame(cx)),
            0,
            "settled cards request zero idle animation frames"
        );

        // Toggling `.disabled(true)` starts the 167 ms greyed fade and settles back to 0 frames.
        if let Some(host) = host_entity {
            cx.update(|_, cx| {
                host.update(cx, |h, cx| {
                    h.disabled = true;
                    cx.notify();
                });
            });
            draw(cx);
            assert!(
                cx.update(|window, cx| window.simulate_next_frame(cx)) > 0,
                "disabled toggle fades smoothly"
            );
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(250));
            draw(cx);
            cx.update(|window, cx| {
                let _ = window.simulate_next_frame(cx);
            });
            draw(cx);
            assert_eq!(
                cx.update(|window, cx| window.simulate_next_frame(cx)),
                0,
                "zero frames after disabled fade settles"
            );
        }
    }

    struct SwapHost {
        title: &'static str,
        line: &'static str,
    }

    impl Render for SwapHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().w(gpui::px(600.0)).p_4().child(
                SummaryCard::new("swap", self.title)
                    .tile(glyph::SETTINGS)
                    .test_selector("swap")
                    .description(div().truncate().child(self.line))
                    .line_text(self.line),
            )
        }
    }

    /// A new title and line cross-fade with the old ones over 83 ms, the old gone after;
    /// without animations the new ones are there at once.
    #[gpui::test]
    fn a_summary_card_cross_fades_its_title_and_line(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(false));
        let (host, cx) = cx.add_window_view(|_, _| SwapHost {
            title: "Facet is running",
            line: "Shortcuts are on",
        });
        draw(cx);
        let frames =
            |cx: &mut VisualTestContext| cx.update(|window, cx| window.simulate_next_frame(cx));
        let set = |cx: &mut VisualTestContext, title: &'static str, line: &'static str| {
            host.update(cx, |h, cx| {
                h.title = title;
                h.line = line;
                cx.notify();
            });
            draw(cx);
        };
        assert!(cx.debug_bounds("swap-title-before").is_none());

        set(
            cx,
            "Shortcuts are paused",
            "Shortcuts stay off until you resume them",
        );
        assert!(
            cx.debug_bounds("swap-title-before").is_some(),
            "the old title fades out over the new"
        );
        assert!(frames(cx) > 0, "the cross-fade runs");
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(100));
        draw(cx);
        let _ = frames(cx);
        draw(cx);
        assert!(
            cx.debug_bounds("swap-title-before").is_none(),
            "the old title is gone once the fade is over"
        );
        assert_eq!(frames(cx), 0, "nothing runs at rest");

        cx.update(|_, cx| cx.set_reduce_motion(true));
        set(cx, "Facet is running", "Shortcuts are on");
        assert!(cx.debug_bounds("swap-title-before").is_none());
        assert_eq!(frames(cx), 0, "without animations it changes at once");
    }

    struct HeroHost {
        state: Option<HeroState>,
        reason: Option<&'static str>,
    }

    impl Render for HeroHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().w(gpui::px(600.0)).p_4().child(
                SummaryCard::new("hero", "Pictures")
                    .tile(glyph::FOLDER)
                    .state(self.state)
                    .status(self.reason)
                    .test_selector("hero")
                    .description(
                        div()
                            .truncate()
                            .debug_selector(|| "hero-line".into())
                            .child("C:/Pictures"),
                    ),
            )
        }
    }

    /// Every `HeroState` draws the 40x40 tile, accent only while `Active`; Paused and
    /// Attention put their glyph at the start of the line, a reason unfolds there too, and an
    /// unknown state (`None`) keeps the one shown last.
    #[gpui::test]
    fn hero_state_tints_tile_and_unfolds_segment(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (host, cx) = cx.add_window_view(|_, _| HeroHost {
            state: Some(HeroState::Active),
            reason: None,
        });
        draw(cx);
        let tile = cx
            .debug_bounds(SUMMARY_TILE_ACTIVE_SELECTOR)
            .unwrap_or_else(|| panic!("active tile"));
        assert_eq!(f32::from(tile.size.width), 40.0);
        assert_eq!(f32::from(tile.size.height), 40.0);
        assert!(cx.debug_bounds(SUMMARY_TILE_MUTED_SELECTOR).is_none());
        assert!(cx.debug_bounds(SUMMARY_SEGMENT_SELECTOR).is_none());
        let title = cx.debug_bounds("hero-title").expect("title");
        let line = cx.debug_bounds("hero-line").expect("line");
        assert_eq!(
            line.left(),
            title.left(),
            "no segment: the line starts under the title"
        );

        let set =
            |cx: &mut VisualTestContext, state: Option<HeroState>, reason: Option<&'static str>| {
                cx.update(|_, cx| {
                    host.update(cx, |h, cx| {
                        h.state = state;
                        h.reason = reason;
                        cx.notify();
                    });
                });
                draw(cx);
                draw(cx);
            };
        for (state, reason, segment) in [
            (HeroState::Off, None, false),
            (HeroState::Off, Some("Auto-save is off"), true),
            (HeroState::Paused, None, true),
            (HeroState::Attention, None, true),
        ] {
            set(cx, Some(state), reason);
            let muted = cx
                .debug_bounds(SUMMARY_TILE_MUTED_SELECTOR)
                .unwrap_or_else(|| panic!("{state:?}: quiet tile"));
            assert_eq!(muted.size, tile.size, "{state:?}: same tile geometry");
            assert!(cx.debug_bounds(SUMMARY_TILE_ACTIVE_SELECTOR).is_none());
            assert_eq!(
                cx.debug_bounds(SUMMARY_SEGMENT_SELECTOR).is_some(),
                segment,
                "{state:?} {reason:?}: segment"
            );
            let line = cx.debug_bounds("hero-line").expect("line");
            assert_eq!(
                line.left() > title.left(),
                segment,
                "{state:?}: line moves right"
            );
        }
        // Not known yet: the card keeps Attention, the state it showed last.
        set(cx, None, None);
        assert!(cx.debug_bounds(SUMMARY_TILE_MUTED_SELECTOR).is_some());
        assert!(cx.debug_bounds(SUMMARY_SEGMENT_SELECTOR).is_some());
        set(cx, Some(HeroState::Active), None);
        assert!(cx.debug_bounds(SUMMARY_TILE_ACTIVE_SELECTOR).is_some());
        let line = cx.debug_bounds("hero-line").expect("line");
        assert_eq!(line.left(), title.left(), "segment folded away");
    }

    #[gpui::test]
    #[allow(clippy::expect_used)]
    fn a11y_section_header_is_level_2_heading(cx: &mut TestAppContext) {
        use crate::widgets::a11y::inspect_node;

        let (_, cx) = cx.add_window_view(|_, _| FoldHost);
        let node = cx.update(|_, cx| {
            let el = super::section_header_el("Capture".into(), false, cx);
            inspect_node(&el)
        });
        let node = node.expect("section_header must emit a heading node");
        assert_eq!(node.role(), gpui::Role::Heading);
        assert_eq!(node.level(), Some(2));
        assert_eq!(node.label(), Some("Capture"));
    }

    #[gpui::test]
    #[allow(clippy::expect_used)]
    fn a11y_disabled_link_card_stays_in_tree_as_disabled_button(cx: &mut TestAppContext) {
        use crate::widgets::a11y::{capture_in_render, inspect_node};

        let node = capture_in_render(cx, |window, cx| {
            let el = SettingsCard::new("dis-link", "Open folder")
                .description("Unavailable right now")
                .disabled(true)
                .on_click(|_, _, _| {})
                .render(window, cx)
                .into_element();
            inspect_node(&el)
        });
        let node = node.expect("disabled link card must stay in accessibility tree");
        assert_eq!(node.role(), gpui::Role::Button);
        assert!(
            node.is_disabled(),
            "disabled link card must report disabled"
        );
        assert_eq!(node.label(), Some("Open folder"));
        assert_eq!(node.description(), Some("Unavailable right now"));
    }

    #[gpui::test]
    #[allow(clippy::expect_used)]
    fn a11y_plain_card_words_and_fresh_live_status(cx: &mut TestAppContext) {
        use crate::widgets::a11y::inspect_node;

        let (_, cx) = cx.add_window_view(|_, _| FoldHost);
        let (plain_node, fresh_node) = cx.update(|_, cx| {
            let p = crate::theme::palette(cx);
            let plain = super::card_words(
                "row",
                "Mouse pointer".into(),
                Some("Shown in screenshots".into()),
                None,
                None,
                false,
                false,
                false,
                false,
                1.0,
                None,
                p.text,
                p.text_secondary,
            );
            let fresh = super::card_words(
                "updates",
                "Facet is up to date".into(),
                Some("Last checked today".into()),
                None,
                None,
                true,
                false,
                false,
                false,
                1.0,
                None,
                p.text,
                p.text_secondary,
            );
            (inspect_node(&plain), inspect_node(&fresh))
        });
        let plain = plain_node.expect("plain SettingsCard words must be in accessibility tree");
        assert_eq!(plain.role(), gpui::Role::Label);
        assert_eq!(plain.label(), Some("Mouse pointer"));
        assert_eq!(plain.description(), Some("Shown in screenshots"));

        let fresh = fresh_node.expect("fresh SettingsCard words must emit Status node");
        assert_eq!(fresh.role(), gpui::Role::Status);
        assert_eq!(fresh.live(), Some(gpui::accesskit::Live::Polite));
    }
}
