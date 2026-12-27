//! An InfoBar, as WinUI draws one: a state worth knowing about that stays until it changes
//! (snip's shortcuts are paused; Core can't be reached; a change couldn't be saved; a key
//! doesn't work), a coloured glyph, a bold title, the message (a line or several) and its
//! actions at the right, on a tinted surface. It is the one design for "something went wrong"
//! in every window, and for the few things Facet asks or tells there ([`Severity::Info`]).

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Hsla, IntoElement, ParentElement as _, RenderOnce, SharedString, Styled as _,
    Window, div, px,
};

use crate::theme::{Palette, TypeRamp as _, palette};
use crate::widgets::icon::glyph;

/// Something that went wrong, as an [`InfoBar`] says it: what happened (the title) and
/// what it means or what to do (the message). Never the error's own text, which goes to the
/// log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Problem {
    /// What happened ("Couldn't save the change").
    pub title: &'static str,
    /// What it means or what to do, one sentence.
    pub message: &'static str,
}

impl Problem {
    /// The bar that says it, Critical.
    pub fn bar(self) -> InfoBar {
        InfoBar::new(Severity::Critical, self.message).title(self.title)
    }
}

/// Why a file could not be written or a folder made, as far as the words go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    /// Windows refused access.
    NoAccess,
    /// The disk is full.
    DiskFull,
    /// Another program has the file open.
    InUse,
    /// Anything else.
    Unknown,
}

impl Cause {
    /// The cause of `e`, by its kind or its Windows error code (`ERROR_ACCESS_DENIED`,
    /// `ERROR_HANDLE_DISK_FULL` and `ERROR_DISK_FULL`, `ERROR_SHARING_VIOLATION` and
    /// `ERROR_LOCK_VIOLATION`).
    pub fn of(e: &std::io::Error) -> Cause {
        use std::io::ErrorKind;
        match (e.kind(), e.raw_os_error()) {
            (ErrorKind::PermissionDenied, _) | (_, Some(5)) => Cause::NoAccess,
            (ErrorKind::StorageFull, _) | (_, Some(39 | 112)) => Cause::DiskFull,
            (ErrorKind::ResourceBusy, _) | (_, Some(32 | 33)) => Cause::InUse,
            _ => Cause::Unknown,
        }
    }
}

/// The message for a cause nobody can act on.
pub const SEE_THE_LOG: &str = "Something went wrong. The details are in Facet\u{2019}s log.";
/// See [`Cause::DiskFull`].
pub const DISK_FULL: &str = "The disk is full.";

/// What a settings write that failed says (Settings, Welcome): one sentence per cause.
pub fn settings_not_written(title: &'static str, e: &snip_settings::WriteError) -> Problem {
    use snip_settings::WriteError;
    let message = match e {
        WriteError::Broken => "Fix the errors in settings.toml, then try again.",
        WriteError::Changed => {
            "Another app changed settings.toml. Check the new settings before trying again."
        }
        WriteError::WouldNotRead => SEE_THE_LOG,
        WriteError::Unreadable(e) | WriteError::Io(e) => match Cause::of(e) {
            Cause::NoAccess => "Facet can\u{2019}t write its settings file.",
            Cause::DiskFull => DISK_FULL,
            Cause::InUse => "Another program has the settings file open.",
            Cause::Unknown => SEE_THE_LOG,
        },
    };
    Problem { title, message }
}

/// What kind of news an [`InfoBar`] brings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    /// A question or news.
    Info,
    /// Something is off on purpose and worth remembering (paused).
    Caution,
    /// Something failed.
    Critical,
}

/// Segoe Fluent Icons: WinUI InfoBar's filled circle and the marks laid over it.
const CIRCLE_FILL: &str = "\u{F136}";
const CIRCLE_BANG: &str = "\u{F13C}";
const CIRCLE_I: &str = "\u{F13F}";
const CIRCLE_CROSS: &str = "\u{F13D}";

/// The bar's tint and its glyph's colour (WinUI's SystemFillColor*Background and
/// SystemFillColor*). In a contrast theme, Window and WindowText: the glyph tells the
/// severity, not a colour.
fn colours(severity: Severity, p: &Palette) -> (Hsla, Hsla) {
    let rgb = |hex: u32| -> Hsla { gpui::rgb(hex).into() };
    if p.high_contrast {
        return (p.layer, p.text);
    }
    match (severity, p.dark) {
        // WinUI's own (SystemFillColorAttentionBackground) is a veil, which would let the
        // scene show through a bar over it: the same colour, opaque.
        (Severity::Info, false) => (rgb(0xf4f5f7), rgb(0x005fb8)),
        (Severity::Info, true) => (rgb(0x2f3132), rgb(0x60cdff)),
        (Severity::Caution, false) => (rgb(0xfff4ce), rgb(0x9d5d00)),
        (Severity::Caution, true) => (rgb(0x433519), rgb(0xfce100)),
        (Severity::Critical, false) => (rgb(0xfde7e9), rgb(0xc42b1c)),
        (Severity::Critical, true) => (rgb(0x442726), rgb(0xff99a4)),
    }
}

/// An InfoBar: a title, a message and its actions.
#[derive(IntoElement)]
pub struct InfoBar {
    severity: Severity,
    title: Option<SharedString>,
    message: AnyElement,
    link: Option<AnyElement>,
    more: Vec<AnyElement>,
    progress: Option<AnyElement>,
    actions: Vec<AnyElement>,
}

impl InfoBar {
    /// A bar saying `message`.
    pub fn new(severity: Severity, message: impl IntoElement) -> InfoBar {
        InfoBar {
            severity,
            title: None,
            message: message.into_any_element(),
            link: None,
            more: Vec::new(),
            progress: None,
            actions: Vec::new(),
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

    /// A link right after the message ([`crate::widgets::controls::TextLink`]).
    pub fn link(mut self, link: impl IntoElement) -> InfoBar {
        self.link = Some(link.into_any_element());
        self
    }

    /// How far it is, under the text and as wide ([`crate::widgets::progress::ProgressLine`]).
    pub fn progress(mut self, line: impl IntoElement) -> InfoBar {
        self.progress = Some(line.into_any_element());
        self
    }

    /// An action at the right (a button), after any given before.
    pub fn action(mut self, action: impl IntoElement) -> InfoBar {
        self.actions.push(action.into_any_element());
        self
    }
}

impl RenderOnce for InfoBar {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = palette(cx);
        let (tint, mark) = colours(self.severity, &p);
        let inner = match self.severity {
            Severity::Info => CIRCLE_I,
            Severity::Caution => CIRCLE_BANG,
            Severity::Critical => CIRCLE_CROSS,
        };
        // WinUI lays the mark's glyph over a filled circle in the severity's colour, aligned
        // with the first line of text (`InfoBarIconMargin`: 0,16,14,16 -> 15 px inside the 1 px
        // border, matching the 20 px first text line).
        let icon = div()
            .relative()
            .flex_none()
            .size(px(16.0))
            .mt(px(15.0))
            .mb(px(15.0))
            .mr(px(14.0))
            .child(glyph(CIRCLE_FILL, 16.0).text_color(mark))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .child(glyph(inner, 16.0).text_color(if p.high_contrast {
                        p.layer
                    } else if p.dark {
                        Hsla::black()
                    } else {
                        Hsla::white()
                    })),
            );
        let has_action = !self.actions.is_empty();
        div()
            .flex()
            .items_start()
            .w_full()
            .min_h(px(48.0))
            .pl(px(15.0))
            .pr(px(if has_action { 8.0 } else { 15.0 }))
            .rounded(px(crate::theme::RADIUS_CONTROL))
            .bg(tint)
            // A contrast theme's 2 px WindowText edge, as its other surfaces have.
            .map(|this| {
                if p.high_contrast {
                    this.border_2().border_color(p.text)
                } else {
                    this.border_1()
                        .border_color(if self.severity == Severity::Info {
                            p.ctrl_stroke
                        } else {
                            p.card_stroke
                        })
                }
            })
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
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap_x(px(4.0))
                                    .min_w_0()
                                    .child(self.message)
                                    .children(self.link),
                            ),
                    )
                    .children(self.more)
                    // 9 under the text (WinUI's row gap of 2 and 7).
                    .when_some(self.progress, |this, line| {
                        this.child(div().w_full().pt(px(7.0)).child(line))
                    }),
            )
            .when(has_action, |this| {
                this.child(
                    div()
                        .flex()
                        .flex_none()
                        .gap(px(8.0))
                        .py(px(7.0))
                        .children(self.actions),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Context, IntoElement, Render, TestAppContext, Window, div, prelude::*, px};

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

    /// Each cause gets its own sentence, never the error's text.
    #[test]
    fn a_failed_write_says_its_cause_in_words() {
        use std::io::{Error, ErrorKind};

        use snip_settings::WriteError;

        use super::{DISK_FULL, SEE_THE_LOG, settings_not_written};

        let said = |e: WriteError| settings_not_written("T", &e).message;
        assert_eq!(
            said(WriteError::Io(Error::from_raw_os_error(5))),
            "Facet can\u{2019}t write its settings file."
        );
        assert_eq!(
            said(WriteError::Io(Error::from_raw_os_error(112))),
            DISK_FULL
        );
        assert_eq!(
            said(WriteError::Unreadable(Error::from_raw_os_error(32))),
            "Another program has the settings file open."
        );
        assert_eq!(
            said(WriteError::Io(Error::new(
                ErrorKind::NotFound,
                "no APPDATA"
            ))),
            SEE_THE_LOG
        );
        assert_eq!(said(WriteError::WouldNotRead), SEE_THE_LOG);
    }

    #[test]
    fn settings_file_problems_explain_how_to_recover() {
        use super::settings_not_written;
        use snip_settings::WriteError;

        let said = |e| settings_not_written("T", &e).message;
        assert_eq!(
            said(WriteError::Broken),
            "Fix the errors in settings.toml, then try again."
        );
        assert_eq!(
            said(WriteError::Changed),
            "Another app changed settings.toml. Check the new settings before trying again."
        );
    }

    /// In a contrast theme the bar is Window with its glyph in WindowText, whatever the
    /// severity; otherwise each severity keeps its tint.
    #[test]
    fn contrast_theme_bars_take_the_system_colours() {
        use crate::theme::Palette;

        let hc = snip_win::HighContrastColors {
            window: [0x00, 0x00, 0x00],
            window_text: [0xff, 0xff, 0xff],
            highlight: [0xd6, 0xb4, 0xfd],
            highlight_text: [0x2b, 0x2b, 0x2b],
            gray_text: [0xa6, 0xa6, 0xa6],
            hotlight: [0x80, 0x80, 0xff],
            btn_face: [0x00, 0x00, 0x00],
            btn_text: [0xff, 0xff, 0xff],
            face_3d: [0x00, 0x00, 0x00],
        };
        let p = Palette::high_contrast(&hc);
        for severity in [Severity::Info, Severity::Caution, Severity::Critical] {
            assert_eq!(super::colours(severity, &p), (p.layer, p.text));
        }
        let mut dark = p;
        dark.high_contrast = false;
        assert_ne!(
            super::colours(Severity::Caution, &dark),
            super::colours(Severity::Critical, &dark)
        );
    }

    #[gpui::test]
    fn info_bar_has_winui_min_height_48(cx: &mut TestAppContext) {
        let (_, cx) = cx.add_window_view(|_, _| InfoHost);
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
