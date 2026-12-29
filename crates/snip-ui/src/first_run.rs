//! The first-run page: shown once, on a fresh install, while
//! Core takes no key. It offers the switches that take each key over from Windows,
//! "Start at sign-in" and, once, whether Win+Shift+S should open snip over administrator
//! windows too (a switch, on at first, its Default apps hint folding out under it). Nothing is
//! written until the page ends: "Done", the window's close button, Alt+F4 and Esc all write
//! the choices as the page shows them (the defaults, unless the user changed some) and
//! `[general] first_run_done = true` in one write through the shared writer, Core is told,
//! and the window closes. Core then takes its keys; with the offer at Yes it registers the
//! link and opens Default apps. If "Done" can't write, the page says so and stays; a close
//! that can't write still closes, and the page shows again at Core's next start (and when
//! Facet is opened), as it does after a first run cut short by a crash.
//!
//! Layout: the settings window's restrained
//! page light behind a 104-DIP header (the icon, the title, the line under it), the choices
//! as the settings window's rows with "On" / "Off" in two groups, Keys and Everywhere, and a
//! footer with Done; the whole page fits the window without scrolling.
//!
//! Entrance: from its first frame, the header and then each group's rows rise into place one
//! after the other as the window opens ([`drill::stagger`]). The footer
//! stays put, and input is never held back. With Windows' "Animation effects" off the page
//! shows at once.

use std::time::Instant;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, BoxShadow, Context, ElementId, FocusHandle, FontWeight, HighlightStyle,
    InteractiveElement as _, IntoElement, KeyDownEvent, Modifiers, ParentElement as _, Render,
    Role, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, StyledText,
    Subscription, Window, div, px,
};
use snip_settings::{Edit, Settings};
use tracing::warn;

use crate::client::{SettingsStore, unknown_folder};
use crate::settings::{
    PRINT_SCREEN_DESCRIPTION, PRINT_SCREEN_TITLE, START_AT_SIGN_IN, START_AT_SIGN_IN_DESCRIPTION,
    Which, spaced, switch,
};
use crate::theme::{Palette, TypeRamp as _, palette};
use crate::widgets::card::{CARD_GAP, CardGroup, SettingsCard, section_header};
use crate::widgets::controls::{ButtonKind, PushButton};
use crate::widgets::drill::{self, staggered};
use crate::widgets::icon::{AppIcon, glyph};
use crate::widgets::info_bar::{Problem, settings_not_written};
use crate::widgets::keycaps::{Keycaps, keys_of_shortcut};
use crate::widgets::motion::{
    BUSY_AFTER, Fold, HOVER_FADE, Transition, decelerate, kept, transition,
};
use crate::widgets::scrollbar::ScrollBar;
use crate::widgets::smooth_scroll::SmoothScroll;
use crate::widgets::title_bar::{NATIVE_CAPTION, TITLE_BAR_HEIGHT, TitleBar};
use crate::widgets::tooltip::tip_trail;

/// The page's title.
pub const TITLE: &str = "Welcome to Facet";
/// The line under it.
pub const INTRO: &str = "Choose which keys Facet takes over. To change them later, open Facet from Start and select Settings, the gear at the top right.";
/// The first group's header.
pub const KEYS: &str = "Keys";
/// The second group's header.
pub const EVERYWHERE: &str = "Everywhere";
/// The Print screen key's row.
pub const PRINT_SCREEN: &str = PRINT_SCREEN_TITLE;
/// The one-time offer (`[shortcuts] always_win_shift_s`), a switch.
pub const OFFER: &str = "Always use this tool for Win + Shift + S";
/// The line under it.
pub const OFFER_DESCRIPTION: &str =
    "Also over administrator windows. Windows asks you to confirm Facet once, in Default apps";
/// The sentence beside "Done".
pub const UNDONE: &str =
    "Snipping Tool stays installed. Turning a switch off later undoes what Facet changed.";
/// The button that writes the choices.
pub const DONE: &str = "Done";
/// What Done says while a slow write runs ([`BUSY_AFTER`]).
pub const SAVING: &str = "Saving\u{2026}";

/// Test lookups (`VisualTestContext::debug_bounds`); recorded only in test builds.
pub const DONE_SELECTOR: &str = "first-run-done";
/// See [`DONE_SELECTOR`]: the page's scrolling body, and what it holds.
pub const BODY_SELECTOR: &str = "first-run-body";
/// See [`BODY_SELECTOR`].
pub const CONTENT_SELECTOR: &str = "first-run-content";
/// The hint under the offer while it is on: the step Windows leaves to the user, worded as
/// the settings window words it.
pub const HINT: &str = snip_win::screenclip::CHOOSE_SNIP;
/// The part of [`HINT`] in semibold.
const HINT_STRONG: &str = "MS-SCREENCLIP";
/// See [`DONE_SELECTOR`]: the line that says the choices could not be written.
pub const PROBLEM_SELECTOR: &str = "first-run-problem";
/// See [`PROBLEM_SELECTOR`]: its title. Done, under it, tries again.
pub const NOT_SAVED: &str = "Couldn\u{2019}t save your choices";

/// The window's height with three key rows: the header (124), the content (Keys 26, three
/// rows 212, Everywhere 46, two rows and the hint 180, the gaps between them 12, 16 below),
/// the footer (65) and the page's top edge (1). A sum of the parts alone leaves out the
/// 4-DIP gaps around the section headers and the edges. Each further key row (Record, while
/// recording is on) adds its 68 and a gap, so the page still fits.
const BASE_HEIGHT: f32 = 682.0;
/// The header's height: 28 above, the title (36) and its two lines (40), 20 below.
const HEADER_H: f32 = 124.0;

/// The window's height for `s`: the page fits it without scrolling (including the 32-DIP
/// integrated WinUI 3 title bar when [`NATIVE_CAPTION`] is enabled).
pub fn window_height(s: &Settings) -> f32 {
    #[allow(clippy::cast_precision_loss)]
    let extra = key_rows(s).count().saturating_sub(2) as f32;
    let bar = if NATIVE_CAPTION {
        TITLE_BAR_HEIGHT
    } else {
        0.0
    };
    BASE_HEIGHT + bar + extra * (68.0 + CARD_GAP)
}
/// The page's sides.
const PAD_X: f32 = 36.0;

/// The key rows, in the Shortcuts page's order; Record only while recording is on.
fn key_rows(s: &Settings) -> impl Iterator<Item = Which> + use<> {
    let recording = s.recording_offered();
    [
        Which::Screenshot,
        Which::Record,
        Which::TextExtractor,
        Which::ColorPicker,
    ]
    .into_iter()
    .filter(move |w| *w != Which::Record || recording)
}

/// A key row's glyph.
fn key_icon(which: Which) -> &'static str {
    match which {
        Which::TextExtractor => glyph::FONT,
        Which::ColorPicker => glyph::EYEDROPPER,
        Which::Record => glyph::VIDEO,
        _ => glyph::CAMERA,
    }
}

/// A key row's line: what the key does (the Shortcuts page adds what Off means; here every
/// switch is plainly a take-over).
fn key_description(which: Which, s: &Settings) -> &'static str {
    match which {
        Which::Record => "Starts a screen recording",
        Which::TextExtractor if !s.text.enabled => "Left to Windows while text recognition is off",
        Which::TextExtractor => "Copies the text in an area",
        Which::ColorPicker => "Picks a colour from the screen",
        _ => "Opens the screenshot overlay",
    }
}

/// The first-run page's content.
pub struct FirstRunPage {
    store: SettingsStore,
    /// The choices so far, on a copy of the settings: nothing is written before "Done".
    choices: Settings,
    done_focus: FocusHandle,
    /// Scroll state of the body, for smooth wheel scrolling when a small screen clips it.
    body_scroll: ScrollHandle,
    /// Why "Done" could not write the choices.
    problem: Option<Problem>,
    /// A "Done" write is currently running on the background executor.
    writing: bool,
    /// The write has run longer than [`BUSY_AFTER`]: Done says "Saving…".
    busy: bool,
    /// The choices were written: the window's closing writes nothing more.
    written: bool,
    /// When the entrance began: `None` before the first frame, `Some(None)` when there is
    /// none (Animation effects off).
    entered: Option<Option<Instant>>,
    _activation: Subscription,
}

impl FirstRunPage {
    /// The page, with the switches as `store` holds them (the defaults on a fresh install)
    /// and the offer at Yes. "Done" has the focus, so Enter takes the choices as they are.
    pub fn new(store: SettingsStore, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut choices = store.get().clone();
        choices.shortcuts.always_win_shift_s = true;
        let done_focus = cx.focus_handle().tab_stop(true);
        done_focus.focus(window, cx);
        // The close button and Alt+F4 take the choices as they stand, as "Done" does.
        // While Done's background write is already in flight, wait for it to finish instead
        // of starting a second synchronous write or closing mid-write.
        let page = cx.weak_entity();
        window.on_window_should_close(cx, move |_, cx| {
            page.update(cx, |page, _| {
                if page.writing {
                    return false;
                }
                page.write_on_close();
                true
            })
            .unwrap_or(true)
        });
        let activation = cx.observe_window_activation(window, |_, _, cx| {
            cx.notify();
        });
        FirstRunPage {
            store,
            choices,
            done_focus,
            body_scroll: ScrollHandle::new(),
            problem: None,
            writing: false,
            busy: false,
            written: false,
            entered: None,
            _activation: activation,
        }
    }

    /// The window closes without "Done": the choices as they stand are written, as "Done"
    /// writes them. The window closes even when they can't be.
    fn write_on_close(&mut self) {
        if self.written || self.writing {
            return;
        }
        let edits = self.edits();
        match self.store.write(&edits, |s| s.general.first_run_done) {
            Ok(()) => self.written = true,
            Err(e) => warn!("first run: choices not written as the page closed: {e}"),
        }
    }

    /// The edits "Done" writes: every choice on the page, as shown, and first run done.
    fn edits(&self) -> Vec<Edit> {
        let flag = |section, key, on: bool| Edit::Set {
            section,
            key,
            value: if on { "true" } else { "false" }.to_owned(),
        };
        let s = &self.choices;
        let mut edits: Vec<Edit> = key_rows(s)
            .filter_map(Which::switch)
            .filter_map(|(lookup, get, _)| {
                let (section, key) = lookup.split_once('.')?;
                Some(flag(section, key, get(s)))
            })
            .collect();
        edits.extend([
            flag(
                "shortcuts",
                "take_print_screen",
                s.shortcuts.take_print_screen,
            ),
            flag("general", "start_at_sign_in", s.general.start_at_sign_in),
            flag(
                "shortcuts",
                "always_win_shift_s",
                s.shortcuts.always_win_shift_s,
            ),
            flag("general", "first_run_done", true),
        ]);
        edits
    }

    /// "Done": writes the choices off the UI thread and closes the window; if they cannot be
    /// written, says so and stays.
    fn done(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.written || self.writing {
            return;
        }
        let Some(path) = self.store.path() else {
            let e = unknown_folder();
            warn!("first run: choices not written: {e}");
            self.problem = Some(settings_not_written(NOT_SAVED, &e));
            cx.notify();
            return;
        };
        let edits = self.edits();
        self.writing = true;
        crate::app::write_started(cx);
        // A slow write says so; a quick one shows nothing.
        cx.spawn(async move |page, cx| {
            cx.background_executor().timer(BUSY_AFTER).await;
            let _ = page.update(cx, |p, cx| {
                if p.writing {
                    p.busy = true;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.spawn_in(window, async move |page, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    snip_settings::write_values(&path, &edits, |s| s.general.first_run_done)
                })
                .await;
            let saved = result.is_ok();
            let _ = page.update_in(cx, |p, window, cx| {
                p.writing = false;
                p.busy = false;
                match result {
                    Ok(written) => {
                        p.store.settle(Some(written), &[]);
                        p.store.tell_changed();
                        p.written = true;
                        window.remove_window();
                    }
                    Err(e) => {
                        warn!("first run: choices not written: {e}");
                        p.problem = Some(settings_not_written(NOT_SAVED, &e));
                        cx.notify();
                    }
                }
            });
            gpui::AsyncApp::update(cx, |cx| crate::app::write_finished(saved, cx));
        })
        .detach();
    }

    /// A switch bound to one choice.
    fn choice_switch(
        &self,
        key: &'static str,
        title: &'static str,
        get: fn(&Settings) -> bool,
        set: fn(&mut Settings, bool),
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let page = cx.entity();
        switch(key, title, get(&self.choices), self.busy, move |on, cx| {
            page.update(cx, |p, cx| {
                // Done may have taken its snapshot since the last frame.
                if p.writing {
                    return;
                }
                set(&mut p.choices, on);
                cx.notify();
            });
        })
    }

    /// The offer: the settings window's row with its switch, and the step Windows leaves to
    /// the user joined under it while the switch is on (it folds away when off).
    fn offer(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let yes = self.choices.shortcuts.always_win_shift_s;
        let card = SettingsCard::new("shortcuts.always_win_shift_s.card", OFFER)
            .icon(glyph::SHIELD)
            .description(OFFER_DESCRIPTION)
            .child(self.choice_switch(
                "shortcuts.always_win_shift_s",
                OFFER,
                |s| s.shortcuts.always_win_shift_s,
                |s, v| s.shortcuts.always_win_shift_s = v,
                cx,
            ));
        let strong = HINT.find(HINT_STRONG).unwrap_or(0);
        let hint = StyledText::new(HINT).with_highlights([(
            strong..strong + HINT_STRONG.len(),
            HighlightStyle {
                font_weight: Some(FontWeight::SEMIBOLD),
                color: Some(p.text),
                ..Default::default()
            },
        )]);
        let hint = SettingsCard::new("first-run-hint", HINT)
            .dependent()
            .compact()
            .title_element(
                div()
                    .flex()
                    .items_start()
                    .gap(px(8.0))
                    .type_caption()
                    .text_color(p.text_secondary)
                    .child(
                        div()
                            .flex_none()
                            .mt(px(1.0))
                            .child(glyph(glyph::INFO, 14.0).text_color(p.accent_text)),
                    )
                    // One line, in a 40-DIP row (about 440 of 498 DIPs).
                    .child(div().flex_1().min_w_0().whitespace_nowrap().child(hint)),
            );
        CardGroup::new()
            .row(card)
            .row_if(hint, yes)
            .into_any_element()
    }

    /// Done: the one accent button (every accent button's design), with the focus when the
    /// page opens. A write that takes longer than [`BUSY_AFTER`] swaps its word to "Saving…".
    fn done_button(&self, cx: &mut Context<Self>) -> AnyElement {
        PushButton::new("done")
            .label(DONE)
            .swaps_to_label(SAVING, self.busy)
            .kind(ButtonKind::Accent)
            .focus(&self.done_focus)
            .min_width(96.0)
            .test_selector(DONE_SELECTOR)
            .on_click(cx.listener(|p, _, window, cx| p.done(window, cx)))
            .into_any_element()
    }
}

/// A shortcut's keycaps, read by screen readers as "Win + Shift + S".
fn caps(id: &'static str, keys: Vec<SharedString>, spoken: SharedString) -> AnyElement {
    div()
        .id(ElementId::from((ElementId::from(id), "keys")))
        .role(Role::Label)
        .aria_label(spoken)
        .mr(px(8.0))
        .child(Keycaps::new(keys).id(ElementId::from((ElementId::from(id), "caps"))))
        .into_any_element()
}

impl Render for FirstRunPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        // The entrance's time, while it runs.
        let now = cx.background_executor().now();
        let reduced = cx.reduce_motion();
        let since = (!reduced)
            .then(|| {
                self.entered
                    .get_or_insert(Some(now))
                    .map(|at| now.saturating_duration_since(at))
                    .filter(|since| *since < drill::stagger_end())
            })
            .flatten();
        if since.is_some() {
            window.request_animation_frame();
        } else if reduced {
            self.entered = Some(None);
        }

        let mut keys: Vec<AnyElement> = vec![section_header(KEYS, true, cx)];
        for which in key_rows(&self.choices) {
            let Some((lookup, get, set)) = which.switch() else {
                continue;
            };
            let shortcut = which.get(&self.choices);
            let keycaps = shortcut.map(keys_of_shortcut).unwrap_or_default();
            let spoken: SharedString = shortcut
                .map(|s| spaced(&s.to_string()).into())
                .unwrap_or_default();
            keys.push(
                SettingsCard::new(lookup, which.title())
                    .icon(key_icon(which))
                    .description(key_description(which, &self.choices))
                    .child(caps(lookup, keycaps, spoken))
                    .child(self.choice_switch(lookup, which.title(), get, set, cx))
                    .into_any_element(),
            );
        }
        keys.push(
            SettingsCard::new("shortcuts.take_print_screen", PRINT_SCREEN)
                .icon(glyph::MONITOR)
                .description(PRINT_SCREEN_DESCRIPTION)
                .child(caps(
                    "print-screen",
                    vec![SharedString::new_static("PrtScn")],
                    SharedString::new_static("PrtScn"),
                ))
                .child(self.choice_switch(
                    "shortcuts.take_print_screen",
                    // The settings window's name for it, the clearer one when heard.
                    PRINT_SCREEN_TITLE,
                    |s| s.shortcuts.take_print_screen,
                    |s, v| s.shortcuts.take_print_screen = v,
                    cx,
                ))
                .into_any_element(),
        );
        let everywhere: Vec<AnyElement> = vec![
            section_header(EVERYWHERE, false, cx),
            SettingsCard::new("general.start_at_sign_in", START_AT_SIGN_IN)
                .icon(glyph::POWER)
                .description(START_AT_SIGN_IN_DESCRIPTION)
                .child(self.choice_switch(
                    "general.start_at_sign_in",
                    START_AT_SIGN_IN,
                    |s| s.general.start_at_sign_in,
                    |s, v| s.general.start_at_sign_in = v,
                    cx,
                ))
                .into_any_element(),
            self.offer(&p, cx),
        ];

        let done = self.done_button(cx);
        let showing = self.problem.is_some();
        // The bar keeps its words while it folds away.
        let problem = kept(
            &ElementId::from("first-run-problem"),
            self.problem,
            window,
            cx,
        );
        let title_bar =
            NATIVE_CAPTION.then(|| TitleBar::new("first-run-title-bar", "Facet").resizable(false));
        let reach = self.body_scroll.max_offset().y;
        let scrolled = reach > px(0.5) && self.body_scroll.offset().y.max(-reach) < px(-0.5);
        let edge: f32 = transition(
            ElementId::from("first-run-scroll-edge"),
            if scrolled { 1.0_f32 } else { 0.0 },
            Transition::new(HOVER_FADE).easing(decelerate()),
            window,
            cx,
        );
        div()
            .id("first-run-page")
            // Esc ends the page as the close button does: the choices are taken.
            .on_key_down(cx.listener(|page, e: &KeyDownEvent, window, cx| {
                if e.keystroke.key == "escape" && e.keystroke.modifiers == Modifiers::none() {
                    cx.stop_propagation();
                    if page.writing {
                        return;
                    }
                    page.write_on_close();
                    window.remove_window();
                }
            }))
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .overflow_hidden()
            .when(p.high_contrast, |this| this.bg(p.layer))
            .text_color(p.text)
            .when_some(title_bar, |this, bar| this.child(bar))
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .bg(p.layer)
                    .border_t_1()
                    .border_color(p.layer_stroke)
                    .when(!p.high_contrast, |this| {
                        this.shadow(vec![
                            BoxShadow::new(px(0.0), px(1.0), p.layer_highlight).inset(),
                        ])
                    })
                    .child(staggered(
                        div()
                            .relative()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(16.0))
                            .h(px(HEADER_H))
                            .px(px(PAD_X))
                            .pt(px(28.0))
                            .pb(px(18.0))
                            .child(AppIcon::new(48.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .min_w_0()
                                    .child(header_title(&p))
                                    .child(header_intro(&p)),
                            ),
                        0,
                        since,
                    ))
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .child(SmoothScroll::new(
                                "first-run-scroll",
                                &self.body_scroll,
                                div()
                                    .id("first-run-body")
                                    .debug_selector(|| BODY_SELECTOR.into())
                                    .relative()
                                    .size_full()
                                    .track_scroll(&self.body_scroll)
                                    .overflow_y_scroll()
                                    .child(
                                        div()
                                            .debug_selector(|| CONTENT_SELECTOR.into())
                                            .flex()
                                            .flex_col()
                                            .gap(px(CARD_GAP))
                                            .px(px(PAD_X))
                                            .pb(px(16.0))
                                            .children(
                                                keys.into_iter()
                                                    .chain(everywhere)
                                                    .enumerate()
                                                    .map(|(ix, row)| staggered(row, ix + 1, since)),
                                            ),
                                    ),
                            ))
                            .child(ScrollBar::vertical(
                                "first-run-scrollbar",
                                &self.body_scroll,
                            ))
                            .when(edge > 0.0 || scrolled, |this| {
                                this.child(
                                    div()
                                        .absolute()
                                        .top_0()
                                        .left_0()
                                        .w_full()
                                        .px(px(PAD_X))
                                        .child(div().h(px(1.0)).bg(p.divider.opacity(edge))),
                                )
                            }),
                    )
                    .child(
                        div()
                            .relative()
                            .flex()
                            .flex_col()
                            .flex_none()
                            .gap(px(12.0))
                            .px(px(PAD_X))
                            .py(px(16.0))
                            .border_t_1()
                            .border_color(p.divider)
                            .child(
                                Fold::new(
                                    "first-run-problem",
                                    showing,
                                    problem.map(|problem| {
                                        div()
                                            .when(showing, |this| {
                                                this.debug_selector(|| PROBLEM_SELECTOR.into())
                                            })
                                            .child(problem.bar().inert(!showing))
                                            .into_any_element()
                                    }),
                                )
                                .gap(12.0),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(16.0))
                                    .child(footer_note(&p))
                                    .child(done),
                            ),
                    ),
            )
            .child(tip_trail())
    }
}

/// The Welcome page's main heading element.
fn header_title(p: &Palette) -> impl gpui::Element {
    div()
        .id("first-run-title")
        .role(Role::Heading)
        .aria_level(1)
        .aria_label(TITLE)
        .type_title()
        .text_color(p.text)
        .child(TITLE)
}

/// The Welcome page's introductory description element.
fn header_intro(p: &Palette) -> impl gpui::Element {
    div()
        .id("first-run-intro")
        .role(Role::Label)
        .aria_label(INTRO)
        .type_body()
        .text_color(p.text_secondary)
        .child(INTRO)
}

/// The Welcome page's footer reassurance element beside Done.
fn footer_note(p: &Palette) -> impl gpui::Element {
    div()
        .id("first-run-footer-note")
        .role(Role::Label)
        .aria_label(UNDONE)
        .flex_1()
        .min_w_0()
        .type_caption()
        .text_color(p.text_secondary)
        .child(UNDONE)
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use gpui::{KeyDownEvent, KeyUpEvent, Keystroke, TestAppContext, px, size};

    use super::{FirstRunPage, INTRO, TITLE, UNDONE, footer_note, header_intro, header_title};
    use crate::client::{SettingsStore, Tell};
    use crate::theme::palette;
    use crate::widgets::a11y::inspect_node;
    use crate::widgets::draw;

    struct Quiet;
    impl Tell for Quiet {
        fn tell(&self, _: snip_ipc::Request) {}
    }

    #[gpui::test]
    fn a11y_welcome_exposes_heading_intro_and_footer(cx: &mut TestAppContext) {
        let store = SettingsStore::open(None, Box::new(Quiet));
        let (_, cx) = cx.add_window_view(|window, cx| FirstRunPage::new(store, window, cx));
        let (title, intro, footer) = cx.update(|_, cx| {
            let p = palette(cx);
            (
                inspect_node(&header_title(&p)),
                inspect_node(&header_intro(&p)),
                inspect_node(&footer_note(&p)),
            )
        });
        let title = title.expect("Welcome title must be in accessibility tree");
        assert_eq!(title.role(), gpui::Role::Heading);
        assert_eq!(title.level(), Some(1));
        assert_eq!(title.label(), Some(TITLE));
        let intro = intro.expect("Welcome intro must be in accessibility tree");
        assert_eq!(intro.role(), gpui::Role::Label);
        assert_eq!(intro.label(), Some(INTRO));
        let footer = footer.expect("Welcome footer must be in accessibility tree");
        assert_eq!(footer.role(), gpui::Role::Label);
        assert_eq!(footer.label(), Some(UNDONE));
    }

    #[gpui::test]
    fn a11y_welcome_keyboard_tab_order_reaches_switches_and_done(cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::app::init_keyboard(cx);
            cx.set_reduce_motion(true);
        });
        let store = SettingsStore::open(None, Box::new(Quiet));
        let (page, cx) = cx.add_window_view(|window, cx| FirstRunPage::new(store, window, cx));
        cx.simulate_resize(size(px(660.0), px(900.0)));
        draw(cx);
        let done_focused = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| page.read(cx).done_focus.is_focused(window))
        };
        assert!(done_focused(cx), "Done must hold initial keyboard focus");

        let before = cx.read(|cx| page.read(cx).choices.shortcuts.always_win_shift_s);
        cx.simulate_keystrokes("shift-tab");
        draw(cx);
        assert!(
            !done_focused(cx),
            "Shift+Tab from Done must move focus to the last switch"
        );
        let space = Keystroke::parse("space").expect("space keystroke");
        cx.simulate_event(KeyDownEvent {
            keystroke: space.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        cx.simulate_event(KeyUpEvent { keystroke: space });
        draw(cx);
        let after = cx.read(|cx| page.read(cx).choices.shortcuts.always_win_shift_s);
        assert_ne!(
            before, after,
            "Space on the focused switch must toggle always_win_shift_s"
        );

        cx.simulate_keystrokes("tab");
        draw(cx);
        assert!(
            done_focused(cx),
            "Tab from the last switch must return focus to Done"
        );
    }
}
