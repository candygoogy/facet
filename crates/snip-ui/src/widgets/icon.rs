//! Icons: Windows 11's own glyphs (Segoe Fluent Icons) for navigation, cards and buttons,
//! and snip's app icon, drawn as vectors, so nothing is decoded when a window opens and they
//! stay sharp at every scale.

use gpui::{
    Div, Hsla, IntoElement, ParentElement as _, RenderOnce, SharedString, Styled as _, div,
    linear_color_stop, linear_gradient, px, svg,
};

use crate::theme::FONT_ICONS;

/// Segoe Fluent Icons' code points used by snip's windows.
pub mod glyph {
    /// Settings (a gear).
    pub(crate) const SETTINGS: &str = "\u{E713}";
    /// A keyboard.
    pub(crate) const KEYBOARD: &str = "\u{E765}";
    /// A camera: the screenshot shortcut.
    pub(crate) const CAMERA: &str = "\u{E722}";
    /// "Aa": text and the Text extractor.
    pub(crate) const FONT: &str = "\u{E8D2}";
    /// A plus.
    pub(crate) const ADD: &str = "\u{E710}";
    /// A monitor: the Print screen key.
    pub(crate) const MONITOR: &str = "\u{E7F4}";
    /// A picture in a speech bubble: the preview after a capture.
    pub(crate) const PREVIEW: &str = "\u{E91C}";
    /// A speaker.
    pub(crate) const VOLUME: &str = "\u{E767}";
    /// The power button: start at sign-in.
    pub(crate) const POWER: &str = "\u{E7E8}";
    /// A document.
    pub(crate) const DOCUMENT: &str = "\u{E8A5}";
    /// A document with bars: the logs.
    pub(crate) const REPORT: &str = "\u{E9F9}";
    /// Two sheets: copy.
    pub(crate) const COPY: &str = "\u{E8C8}";
    /// A box with an arrow out: opens elsewhere.
    pub(crate) const OPEN_OUT: &str = "\u{E8A7}";
    /// A globe: going online.
    pub(crate) const GLOBE: &str = "\u{E774}";
    /// Two arrows going round: updates.
    pub(crate) const SYNC: &str = "\u{E895}";
    /// Three dots.
    pub(crate) const MORE: &str = "\u{E712}";
    /// An arrow pointing left: back to the view before.
    pub(crate) const BACK: &str = "\u{E72B}";
    /// An arrow turning back: reset.
    pub(crate) const UNDO: &str = "\u{E7A7}";
    /// A cross.
    pub(crate) const CANCEL: &str = "\u{E711}";
    /// A chevron down.
    pub(crate) const CHEVRON_DOWN: &str = "\u{E70D}";
    /// Pause.
    pub(crate) const PAUSE: &str = "\u{E769}";
    /// Play / resume.
    pub(crate) const PLAY: &str = "\u{E768}";
    /// Info circle.
    pub(crate) const INFO: &str = "\u{E946}";
    /// A check mark.
    pub(crate) const CHECK: &str = "\u{E73E}";
    /// A taskbar: the tray icon.
    pub(crate) const TASKBAR: &str = "\u{E75B}";
    /// A folder.
    pub(crate) const FOLDER: &str = "\u{E8B7}";
    /// An open folder.
    pub(crate) const FOLDER_OPEN: &str = "\u{E838}";
    /// A pencil: quick mark-up.
    pub(crate) const EDIT: &str = "\u{E70F}";
    /// A dashed square of squares: the snipping area.
    pub(crate) const SELECT_AREA: &str = "\u{E8B3}";
    /// Two sliders: the tool a capture starts with.
    pub(crate) const SLIDERS: &str = "\u{E9E9}";
    /// A floppy disk: saving.
    pub(crate) const SAVE: &str = "\u{E74E}";
    /// A bell: a message after a capture.
    pub(crate) const BELL: &str = "\u{EA8F}";
    /// An eyedropper: the colour picker.
    pub(crate) const EYEDROPPER: &str = "\u{EF3C}";
    /// A magnifying glass: the magnifier while selecting.
    pub(crate) const ZOOM: &str = "\u{E71E}";
    /// A triangle with "!": something needs a look.
    pub(crate) const WARNING: &str = "\u{E7BA}";
    /// A video camera (`Video`).
    pub(crate) const VIDEO: &str = "\u{E714}";
    /// A microphone (`Microphone`).
    pub(crate) const MICROPHONE: &str = "\u{E720}";
    /// A speedometer (`SpeedHigh`): the frame rate.
    pub(crate) const SPEED: &str = "\u{EC4A}";
    /// A mouse (`Mouse`).
    pub(crate) const MOUSE: &str = "\u{E962}";
    /// Shield (the administrator question).
    pub(crate) const SHIELD: &str = "\u{EA18}";
    /// A stopwatch (`Stopwatch`): the countdown.
    pub(crate) const STOPWATCH: &str = "\u{E916}";
    /// Window caption: minimize (`ChromeMinimize`).
    pub(crate) const CHROME_MINIMIZE: &str = "\u{E921}";
    /// Window caption: maximize (`ChromeMaximize`).
    pub(crate) const CHROME_MAXIMIZE: &str = "\u{E922}";
    /// Window caption: restore (`ChromeRestore`).
    pub(crate) const CHROME_RESTORE: &str = "\u{E923}";
    /// Window caption: close (`ChromeClose`).
    pub(crate) const CHROME_CLOSE: &str = "\u{E8BB}";
    /// A game controller (`Game`): full-screen game mode.
    pub(crate) const GAME: &str = "\u{E7FC}";
    /// A pin (`Pin`): Pin to screen, as Quick markup's Pin button.
    pub(crate) const PIN: &str = "\u{E718}";
}

/// A glyph of Segoe Fluent Icons, `size` px square, in the text colour around it.
pub(crate) fn glyph(code: &'static str, size: f32) -> Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(size))
        .font_family(FONT_ICONS)
        .text_size(px(size))
        .line_height(px(size))
        .child(SharedString::new_static(code))
}

/// A settings page's navigation icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tile {
    /// General.
    General,
    /// Shortcuts.
    Shortcuts,
    /// Screenshots.
    Screenshots,
    /// Recording.
    Recording,
    /// Text recognition.
    Text,
    /// About.
    About,
}

/// The app icon's mark (the `snip` symbol, 48 units): heavier corners, a centre.
const APP_MARK: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 48 48"><g fill="none" stroke="#fff" stroke-width="4.2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 20V12h8"/><path d="M28 12h8v8"/><path d="M36 28v8h-8"/><path d="M20 36h-8v-8"/></g><rect x="19" y="19" width="10" height="10" rx="2.5" fill="#fff" fill-opacity=".92"/></svg>"##;

impl Tile {
    /// WinUI 3 Segoe Fluent Icons glyph for this settings page.
    pub(crate) fn glyph(self) -> &'static str {
        match self {
            Tile::General => glyph::SETTINGS,
            Tile::Shortcuts => glyph::KEYBOARD,
            Tile::Screenshots => glyph::CAMERA,
            Tile::Recording => glyph::VIDEO,
            Tile::Text => glyph::FONT,
            Tile::About => glyph::INFO,
        }
    }
}

/// A rounded square in a diagonal gradient for the app icon.
fn tile_base(size: f32, radius: f32, (from, to): (u32, u32)) -> Div {
    let from: Hsla = gpui::rgb(from).into();
    let to: Hsla = gpui::rgb(to).into();
    div()
        .relative()
        .flex_none()
        .size(px(size))
        .rounded(px(radius))
        .bg(linear_gradient(
            135.0,
            linear_color_stop(from, 0.0),
            linear_color_stop(to, 1.0),
        ))
        .child(
            div()
                .absolute()
                .inset_0()
                .rounded(px(radius))
                .bg(linear_gradient(
                    180.0,
                    linear_color_stop(Hsla::white().opacity(0.35), 0.0),
                    linear_color_stop(Hsla::white().opacity(0.0), 0.5),
                )),
        )
}

/// A white mark centred on the app icon.
fn mark(data: &'static [u8], size: f32) -> impl IntoElement {
    div()
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .child(svg().data(data).size(px(size)).text_color(Hsla::white()))
}

/// snip's app icon, `size` px square, as `assets/snip.ico` shows it.
#[derive(IntoElement)]
pub struct AppIcon {
    size: f32,
}

impl AppIcon {
    /// The icon at `size` px.
    pub fn new(size: f32) -> AppIcon {
        AppIcon { size }
    }
}

impl RenderOnce for AppIcon {
    fn render(self, _: &mut gpui::Window, _: &mut gpui::App) -> impl IntoElement {
        let s = self.size;
        // The symbol's square is 44 of 48 units, rounded 11.
        let inner = s * 44.0 / 48.0;
        let radius = s * 11.0 / 48.0;
        div()
            .flex_none()
            .size(px(s))
            .flex()
            .items_center()
            .justify_center()
            .child(
                tile_base(inner, radius, (0x4cc2ff, 0x0067c0))
                    // The rim: a faint white line just inside the edge.
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .rounded(px(radius))
                            .border_1()
                            .border_color(Hsla::white().opacity(0.22)),
                    )
                    .child(mark(APP_MARK, inner * 48.0 / 44.0)),
            )
    }
}
