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
        // WinUI lays the mark's glyph over a filled circle in the severity's colour, aligned
        // with the first line of text (`InfoBarIconMargin`: 0,16,14,16 -> 15 px inside the 1 px
        // border, matching the 20 px first text line).
        let icon =
            div()
                .relative()
                .flex_none()
                .size(px(16.0))
                .mt(px(15.0))
                .mb(px(15.0))
                .mr(px(14.0))
                .child(glyph(CIRCLE_FILL, 16.0).text_color(mark))
                .child(div().absolute().inset_0().child(
                    glyph(inner, 16.0).text_color(if p.dark {
                        Hsla::black()
                    } else {
                        Hsla::white()
                    }),
                ));
        let has_action = self.action.is_some();
        div()
            .flex()
            .items_start()
            .w_full()
            .min_h(px(48.0))
            .pl(px(15.0))
            .pr(px(if has_action { 8.0 } else { 15.0 }))
            .rounded(px(crate::theme::RADIUS_CONTROL))
            .bg(tint)
            .border_1()
            .border_color(p.card_stroke)
            .child(icon)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .pt(px(13.0))
                    .pb(px(13.0))
                    .when(has_action, |this| this.mr(px(12.0)))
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
            .when_some(self.action, |this, a| {
                this.child(div().flex_none().py(px(7.0)).child(a))
            })
    }
}

#[cfg(test)]
mod tests {
    use gpui::{
        AppContext as _, Context, IntoElement, Render, TestAppContext, Window, div, prelude::*, px,
    };
    use gpui_component::Root;

    use super::{InfoBar, Severity};

    struct InfoHost;

    impl Render for InfoHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().w(px(500.0)).p_4().child(
                div()
                    .debug_selector(|| "ib-caution".into())
                    .child(InfoBar::new(Severity::Caution, "Shortcuts are paused")),
            )
        }
    }

    #[gpui::test]
    fn info_bar_has_winui_min_height_48(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let (_, cx) = cx.add_window_view(|window, cx| {
            let host = cx.new(|_| InfoHost);
            Root::new(host, window, cx)
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
        let b = cx
            .debug_bounds("ib-caution")
            .unwrap_or_else(|| panic!("InfoBar rendered"));
        assert!(
            f32::from(b.size.height) >= 48.0 - 0.01,
            "height {} < 48",
            f32::from(b.size.height)
        );
    }
}
