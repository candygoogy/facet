//! Icons: Windows 11's own glyphs (Segoe Fluent Icons) for cards and buttons, the colour
//! tiles of the settings window's navigation, and snip's app icon, drawn as vectors, so
//! nothing is decoded when a window opens and they stay sharp at
//! every scale.

use gpui::{
    Div, FontWeight, Hsla, IntoElement, ParentElement as _, RenderOnce, SharedString, Styled as _,
    div, linear_color_stop, linear_gradient, px, svg,
};

use crate::theme::{FONT_DISPLAY, FONT_ICONS};

/// The corners of a navigation tile at 24 px, scaled with its size: an icon, not a control,
/// so it keeps its own rounder shape.
const TILE_RADIUS: f32 = 6.0;

/// Segoe Fluent Icons' code points used by snip's windows.
pub mod glyph {
    /// Settings (a gear).
    pub const SETTINGS: &str = "\u{E713}";
    /// A keyboard.
    pub const KEYBOARD: &str = "\u{E765}";
    /// A camera: the screenshot shortcut.
    pub const CAMERA: &str = "\u{E722}";
    /// "Aa": text and the Text extractor.
    pub const FONT: &str = "\u{E8D2}";
    /// A plus.
    pub const ADD: &str = "\u{E710}";
    /// A monitor: the Print screen key.
    pub const MONITOR: &str = "\u{E7F4}";
    /// A picture in a speech bubble: the preview after a capture.
    pub const PREVIEW: &str = "\u{E91C}";
    /// A speaker.
    pub const VOLUME: &str = "\u{E767}";
    /// The power button: start at sign-in.
    pub const POWER: &str = "\u{E7E8}";
    /// A window with a shield: administrator windows.
    pub const ADMIN: &str = "\u{E7EF}";
    /// A document.
    pub const DOCUMENT: &str = "\u{E8A5}";
    /// A document with bars: the logs.
    pub const REPORT: &str = "\u{E9F9}";
    /// Two sheets: copy.
    pub const COPY: &str = "\u{E8C8}";
    /// A box with an arrow out: opens elsewhere.
    pub const OPEN_OUT: &str = "\u{E8A7}";
    /// Three dots.
    pub const MORE: &str = "\u{E712}";
    /// An arrow pointing left: back to the view before.
    pub const BACK: &str = "\u{E72B}";
    /// An arrow turning back: reset.
    pub const UNDO: &str = "\u{E7A7}";
    /// A cross.
    pub const CANCEL: &str = "\u{E711}";
    /// A chevron down.
    pub const CHEVRON_DOWN: &str = "\u{E70D}";
    /// A chevron right.
    pub const CHEVRON_RIGHT: &str = "\u{E76C}";
    /// Pause.
    pub const PAUSE: &str = "\u{E769}";
    /// Play / resume.
    pub const PLAY: &str = "\u{E768}";
    /// Info circle.
    pub const INFO: &str = "\u{E946}";
    /// A check mark.
    pub const CHECK: &str = "\u{E73E}";
    /// A taskbar: the tray icon.
    pub const TASKBAR: &str = "\u{E75B}";
    /// A letter and a character: languages.
    pub const LANGUAGE: &str = "\u{F2B7}";
    /// A folder.
    pub const FOLDER: &str = "\u{E8B7}";
    /// An open folder.
    pub const FOLDER_OPEN: &str = "\u{E838}";
    /// A pencil: quick mark-up.
    pub const EDIT: &str = "\u{E70F}";
    /// A dashed square of squares: the snipping area.
    pub const SELECT_AREA: &str = "\u{E8B3}";
    /// Two sliders: the tool a capture starts with.
    pub const SLIDERS: &str = "\u{E9E9}";
    /// A floppy disk: saving.
    pub const SAVE: &str = "\u{E74E}";
    /// A bell: a message after a capture.
    pub const BELL: &str = "\u{EA8F}";
    /// An eyedropper: the colour picker.
    pub const EYEDROPPER: &str = "\u{EF3C}";
    /// A magnifying glass: the magnifier while selecting.
    pub const ZOOM: &str = "\u{E71E}";
    /// A triangle with "!": something needs a look.
    pub const WARNING: &str = "\u{E7BA}";
    /// A video camera (`Video`).
    pub const VIDEO: &str = "\u{E714}";
    /// A microphone (`Microphone`).
    pub const MICROPHONE: &str = "\u{E720}";
    /// A speedometer (`SpeedHigh`): the frame rate.
    pub const SPEED: &str = "\u{EC4A}";
    /// A mouse (`Mouse`).
    pub const MOUSE: &str = "\u{E962}";
    /// Shield (the administrator question).
    pub const SHIELD: &str = "\u{EA18}";
    /// A stopwatch (`Stopwatch`): the countdown.
    pub const STOPWATCH: &str = "\u{E916}";
}

/// A glyph of Segoe Fluent Icons, `size` px square, in the text colour around it.
pub fn glyph(code: &'static str, size: f32) -> Div {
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

/// The tile of a settings page in the navigation: each page its own hue, snip's tile family.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tile {
    /// General: grey-blue, a gear.
    General,
    /// Shortcuts: violet, a keyboard.
    Shortcuts,
    /// Screenshots: blue, the capture corners.
    Screenshots,
    /// Recording: red, a video camera.
    Recording,
    /// Text recognition: orange, "Aa".
    Text,
    /// About: green, an "i".
    About,
}

/// The `n-gen` mark: a gear of eight spokes.
const GEAR: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><circle cx="12" cy="12" r="5.2" fill="none" stroke="#fff" stroke-width="1.8"/><g stroke="#fff" stroke-width="2.2" stroke-linecap="round"><path d="M12 4.6v1.6M12 17.8v1.6M4.6 12h1.6M17.8 12h1.6M6.8 6.8l1.1 1.1M16.1 16.1l1.1 1.1M6.8 17.2l1.1-1.1M16.1 7.9l1.1-1.1"/></g><circle cx="12" cy="12" r="1.8" fill="#fff"/></svg>"##;
/// `n-key`: a keyboard.
const KEYS: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect x="4.5" y="7.5" width="15" height="9.5" rx="2" fill="none" stroke="#fff" stroke-width="1.6"/><g fill="#fff"><rect x="7" y="10" width="1.8" height="1.6" rx=".4"/><rect x="10.1" y="10" width="1.8" height="1.6" rx=".4"/><rect x="13.2" y="10" width="1.8" height="1.6" rx=".4"/><rect x="8.5" y="13.2" width="7" height="1.6" rx=".6"/></g></svg>"##;
/// `n-shot`: the four corners of a selection around a square.
const CORNERS: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><g fill="none" stroke="#fff" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M6 10V6h4M14 6h4v4M18 14v4h-4M10 18H6v-4"/></g><rect x="10" y="10" width="4" height="4" rx="1" fill="#fff"/></svg>"##;
/// The `t-rec` tile: a video camera with its lens.
const CAMERA: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect x="4.2" y="7.4" width="11" height="9.2" rx="2.2" fill="none" stroke="#fff" stroke-width="1.8"/><path d="M15.2 10.6l4.2-2.3v7.4l-4.2-2.3z" fill="#fff" stroke="#fff" stroke-width="1.2" stroke-linejoin="round"/><circle cx="9.7" cy="12" r="1.7" fill="#fff"/></svg>"##;
/// `n-about`: an "i".
const INFO: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><circle cx="12" cy="8" r="1.4" fill="#fff"/><rect x="10.9" y="10.6" width="2.2" height="7" rx="1.1" fill="#fff"/></svg>"##;
/// The app icon's mark (the `snip` symbol, 48 units): heavier corners, a centre.
const APP_MARK: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 48 48"><g fill="none" stroke="#fff" stroke-width="4.2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 20V12h8"/><path d="M28 12h8v8"/><path d="M36 28v8h-8"/><path d="M20 36h-8v-8"/></g><rect x="19" y="19" width="10" height="10" rx="2.5" fill="#fff" fill-opacity=".92"/></svg>"##;

impl Tile {
    /// The gradient, top-left to bottom-right.
    fn colours(self) -> (u32, u32) {
        match self {
            Tile::General => (0x8e9bb3, 0x4b5874),
            Tile::Shortcuts => (0xa98bff, 0x5b3fd6),
            Tile::Screenshots => (0x4cc2ff, 0x0067c0),
            Tile::Recording => (0xff8a8a, 0xd9404f),
            Tile::Text => (0xffb35c, 0xe8590c),
            Tile::About => (0x5ee0b8, 0x0b8f73),
        }
    }
}

/// A rounded square in a diagonal gradient with the light from above (the `#is`
/// gloss), holding `mark`.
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

/// A white mark centred on a tile.
fn mark(data: &'static [u8], size: f32) -> impl IntoElement {
    div()
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .child(svg().data(data).size(px(size)).text_color(Hsla::white()))
}

/// The colour tile of a navigation item, `size` px square (24 in the navigation).
#[derive(IntoElement)]
pub struct NavTile {
    tile: Tile,
    size: f32,
}

impl NavTile {
    /// `tile` at `size` px.
    pub fn new(tile: Tile, size: f32) -> NavTile {
        NavTile { tile, size }
    }
}

impl RenderOnce for NavTile {
    fn render(self, _: &mut gpui::Window, _: &mut gpui::App) -> impl IntoElement {
        let size = self.size;
        let base = tile_base(size, size * TILE_RADIUS / 24.0, self.tile.colours());
        match self.tile {
            Tile::General => base.child(mark(GEAR, size)),
            Tile::Shortcuts => base.child(mark(KEYS, size)),
            Tile::Screenshots => base.child(mark(CORNERS, size)),
            Tile::Recording => base.child(mark(CAMERA, size)),
            Tile::About => base.child(mark(INFO, size)),
            // Text in an SVG needs its fonts; the real font draws "Aa" sharper anyway.
            Tile::Text => base.child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .font_family(FONT_DISPLAY)
                    .font_weight(FontWeight::BOLD)
                    .text_size(px(size * 11.0 / 24.0))
                    .line_height(px(size))
                    .text_color(Hsla::white())
                    .child("Aa"),
            ),
        }
    }
}

/// snip's app icon, `size` px square, as `assets/snip.ico` shows it, with its soft blue
/// shadow when `lifted`.
#[derive(IntoElement)]
pub struct AppIcon {
    size: f32,
    lifted: bool,
}

impl AppIcon {
    /// The icon at `size` px.
    pub fn new(size: f32) -> AppIcon {
        AppIcon {
            size,
            lifted: false,
        }
    }

    /// With a soft shadow beneath, as on About's card.
    pub fn lifted(mut self) -> AppIcon {
        self.lifted = true;
        self
    }
}

impl RenderOnce for AppIcon {
    fn render(self, _: &mut gpui::Window, _: &mut gpui::App) -> impl IntoElement {
        let s = self.size;
        // The symbol's square is 44 of 48 units, rounded 11.
        let inner = s * 44.0 / 48.0;
        let radius = s * 11.0 / 48.0;
        let shadow = gpui::BoxShadow::new(px(0.0), px(s / 8.0), gpui::rgba(0x0050b44d).into())
            .blur_radius(px(s * 18.0 / 64.0));
        div()
            .flex_none()
            .size(px(s))
            .flex()
            .items_center()
            .justify_center()
            .child(
                tile_base(inner, radius, (0x4cc2ff, 0x0067c0))
                    .when_lifted(self.lifted, shadow)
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

/// A shadow only when asked.
trait WhenLifted {
    fn when_lifted(self, lifted: bool, shadow: gpui::BoxShadow) -> Self;
}

impl WhenLifted for Div {
    fn when_lifted(self, lifted: bool, shadow: gpui::BoxShadow) -> Div {
        if lifted {
            self.shadow(vec![shadow])
        } else {
            self
        }
    }
}
