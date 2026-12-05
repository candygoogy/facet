//! An InfoBar, as WinUI draws one: a state worth knowing about that stays until it changes
//! (snip's shortcuts are paused; Core can't be reached; a change couldn't be saved; a key
//! doesn't work), a coloured glyph, a bold title, the message (a line or several) and at
//! most one action at the right, on a tinted surface. It is the one design for "something
//! went wrong" in every window.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Hsla, IntoElement, ParentElement as _, RenderOnce, SharedString, Styled as _,
    Window, div, px,
};

use crate::theme::{Palette, TypeRamp as _, palette};
use crate::widgets::icon::glyph;

/// What kind of news an [`InfoBar`] brings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    /// Something is off on purpose and worth remembering (paused).
    Caution,
    /// Something failed.
    Critical,
}

/// Segoe Fluent Icons: WinUI InfoBar's filled circle and the marks laid over it.
const CIRCLE_FILL: &str = "\u{F136}";
const CIRCLE_BANG: &str = "\u{F13C}";
const CIRCLE_CROSS: &str = "\u{F13D}";

/// The bar's tint and its glyph's colour (WinUI's SystemFillColor*Background and
/// SystemFillColor*).
fn colours(severity: Severity, p: &Palette) -> (Hsla, Hsla) {
    let rgb = |hex: u32| -> Hsla { gpui::rgb(hex).into() };
    match (severity, p.dark) {
        (Severity::Caution, false) => (rgb(0xfff4ce), rgb(0x9d5d00)),
        (Severity::Caution, true) => (rgb(0x433519), rgb(0xfce100)),
        (Severity::Critical, false) => (rgb(0xfde7e9), rgb(0xc42b1c)),
        (Severity::Critical, true) => (rgb(0x442726), rgb(0xff99a4)),
    }
}

/// An InfoBar: a title, a message and an optional action.
#[derive(IntoElement)]
pub struct InfoBar {
    severity: Severity,
    title: Option<SharedString>,
    message: AnyElement,
    more: Vec<AnyElement>,
    action: Option<AnyElement>,
}

impl InfoBar {
    /// A bar saying `message`.
    pub fn new(severity: Severity, message: impl IntoElement) -> InfoBar {
        InfoBar {
            severity,
            title: None,
            message: message.into_any_element(),
            more: Vec::new(),
            action: None,
        }
    }

    /// Another line under the message.
    pub fn line(mut self, line: impl IntoElement) -> InfoBar {
        self.more.push(line.into_any_element());
        self
    }

    /// The bold words before the message.
    pub fn title(mut self, title: impl Into<SharedString>) -> InfoBar {
        self.title = Some(title.into());
        self
    }

    /// The one action, at the right (a button).
    pub fn action(mut self, action: impl IntoElement) -> InfoBar {
        self.action = Some(action.into_any_element());
        self
    }
}

impl RenderOnce for InfoBar {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = palette(cx);
        let (tint, mark) = colours(self.severity, &p);
        let inner = match self.severity {
            Severity::Caution => CIRCLE_BANG,
            Severity::Critical => CIRCLE_CROSS,
        };
        // WinUI lays the mark's glyph over a filled circle in the severity's colour.
        let icon =
            div()
                .relative()
                .flex_none()
                .size(px(16.0))
                .child(glyph(CIRCLE_FILL, 16.0).text_color(mark))
                .child(div().absolute().inset_0().child(
                    glyph(inner, 16.0).text_color(if p.dark {
                        Hsla::black()
                    } else {
                        Hsla::white()
                    }),
                ));
        div()
            .flex()
            .items_center()
            .gap(px(12.0))
            .w_full()
            .min_h(px(48.0))
            .pl(px(14.0))
            .pr(px(8.0))
            .py(px(8.0))
            .rounded(px(crate::theme::RADIUS_CONTROL))
            .bg(tint)
            .border_1()
            .border_color(p.card_stroke)
            // The caution mark is Windows' warning triangle; a failure keeps WinUI's
            // filled circle.
            .map(|this| {
                if self.severity == Severity::Caution {
                    this.child(glyph(glyph::WARNING, 16.0).text_color(mark))
                } else {
                    this.child(icon)
                }
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.0))
                    .type_body()
                    .text_color(p.text)
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_x(px(12.0))
                            .when_some(self.title, |this, t| {
                                this.child(div().type_body_strong().child(t))
                            })
                            .child(div().child(self.message)),
                    )
                    .children(self.more),
            )
            .when_some(self.action, |this, a| this.child(a))
    }
}
