//! The overlay's colour picker reached from the capture bar's
//! More tools menu, it replaces the capture bar with its own bar and shows a magnifier
//! beside the pointer, with the value under it. A click fixes the colour on the bar;
//! clicking its value there copies it. The bar shows only fixed colours, so a move repaints
//! the magnifier and nothing else.
//!
//! The magnifier needs the frozen screen's pixels at every move. Reading 11 × 11 pixels
//! back from the graphics card at each move would wait for the card each time, so the
//! whole desktop is read back once when the picker opens ([`start_read`], without
//! waiting), and each move then copies its pixels from memory.
//!
//! Opened by its own key ([`Picker::by_key`]) the picker opens with the overlay, the
//! pointer already on the pixel wanted: the 11 × 11 pixels around it are read first, so
//! the first frame's magnifier never waits for the whole desktop, which is read from the
//! same freeze meanwhile. With no dim to ride, its magnifier fades in over 83 ms where it
//! first appears ([`snip_render::LOUPE`]). Until the pointer-free picture is in, the
//! magnifier shows the first one, which may hold the pointer right under it; when it comes
//! the pixels are read again ([`Picker::reread`]), and a pick before then waits for it.
//!
//! The editor shows the same bar for its colour picker; the functions at the end run it in
//! both windows.

use std::time::Instant;

use snip_capture::{Frozen, Readback, start_read};
use snip_geometry::{Bitmap, Layout, Point, Rect, Region, Selection};
use snip_render::{
    Bar, BarResponse, Cells, ColorFormat, ControlId, ControlState, LOUPE, MAGNIFIER_CELLS,
    Magnifier, MagnifierView, MenuKey, Presence, Readout, cells_around, magnifier,
};
use snip_settings::PickerCopyFormat;
use tracing::{info, warn};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_DOWN, VK_ESCAPE, VK_RETURN, VK_SPACE, VK_TAB, VK_UP,
};

/// The desktop's pixels.
enum Pixels {
    /// On their way back from the graphics card.
    Reading(Readback),
    /// In memory: the virtual desktop's, its top-left at the picker's `origin`.
    Ready(Bitmap),
    /// They could not be read: the picker shows no magnifier and picks no colour.
    Failed,
}

/// The colour picker while it is open.
pub(crate) struct Picker {
    /// The capture bar it replaced, shown again by Back.
    pub(crate) capture_bar: Bar,
    /// An empty selection, shown instead of the session's while picking: the selection,
    /// its marks, Quick markup's toolbar and drawing stay as they are, unseen.
    pub(crate) blank: Selection,
    /// How the value is written.
    pub(crate) format: ColorFormat,
    /// The colour on the bar (`[b, g, r, a]`; alpha 0: none yet), fixed by a click (or
    /// Enter).
    pub(crate) color: [u8; 4],
    /// The magnifier and the pixels it shows, while the pointer is on the screen (not on
    /// the bar).
    shown: Option<(Magnifier, Bitmap)>,
    /// Where the desktop's pixels start: the virtual desktop's top-left.
    origin: Point,
    pixels: Pixels,
    /// The pixels around the pointer where the picker opened by its key, read ahead of the
    /// whole desktop: they serve that point until the desktop's pixels are in.
    first: Option<(Point, Bitmap)>,
    /// Opened from the capture bar's More tools: Back (and Esc) return to it. Opened by its
    /// own key there is no capture bar to return to: no Back, and Esc closes the overlay.
    pub(crate) can_return: bool,
    /// The magnifier's first appearance: opened by its key it fades in ([`LOUPE`]); from
    /// More tools it rides the dim's fade and shows at once.
    entrance: Presence,
}

impl Picker {
    /// Opens the picker over `frozen` (the screen of `layout`), in place of `capture_bar`,
    /// and starts reading the desktop's pixels back.
    pub(crate) fn new(
        frozen: &Frozen,
        layout: &Layout,
        capture_bar: Bar,
        blank: Selection,
        format: ColorFormat,
    ) -> Picker {
        let bounds = layout.virtual_bounds();
        Picker {
            capture_bar,
            blank,
            format,
            color: [0; 4],
            shown: None,
            origin: Point {
                x: bounds.left,
                y: bounds.top,
            },
            pixels: read(frozen, bounds),
            first: None,
            can_return: true,
            entrance: Presence::shown_at_once(LOUPE, false),
        }
    }

    /// Opens the picker by its own key, with the overlay over `frozen` just frozen: no Back
    /// ([`Picker::can_return`]). The pixels around the pointer at `at` are read first and
    /// waited for (a copy of 11 × 11 pixels), then the whole desktop's read is started
    /// without waiting: the first frame's magnifier shows at `at` without waiting for it.
    /// Where it first appears the magnifier fades in, with `animations` (Windows'
    /// "Animation effects") on.
    pub(crate) fn by_key(
        frozen: &Frozen,
        layout: &Layout,
        capture_bar: Bar,
        blank: Selection,
        format: ColorFormat,
        at: Option<Point>,
        animations: bool,
    ) -> Picker {
        let first = at.and_then(|at| read_around(frozen, layout, at).map(|cells| (at, cells)));
        Picker {
            first,
            can_return: false,
            entrance: Presence::new(LOUPE, animations),
            ..Picker::new(frozen, layout, capture_bar, blank, format)
        }
    }

    /// The frozen screen changed (the pointer-free picture came in): its pixels are read
    /// again, those around the pointer at `at` first and waited for (as [`Picker::by_key`]
    /// does), and the magnifier shows them at once, still where it was, without fading in
    /// again.
    pub(crate) fn reread(&mut self, frozen: &Frozen, layout: &Layout, at: Option<Point>) {
        self.first = at.and_then(|at| read_around(frozen, layout, at).map(|cells| (at, cells)));
        self.pixels = read(frozen, layout.virtual_bounds());
        self.follow(at, layout);
    }

    /// The desktop's pixels, waiting for the graphics card the first time if it has not
    /// copied them yet.
    fn pixels(&mut self) -> Option<&Bitmap> {
        if let Pixels::Reading(r) = &mut self.pixels {
            self.pixels = match r.wait() {
                Ok(picture) => {
                    info!(
                        w = picture.bitmap.size.w,
                        h = picture.bitmap.size.h,
                        "colour picker: the screen's pixels are in"
                    );
                    Pixels::Ready(picture.bitmap)
                }
                Err(e) => {
                    warn!("colour picker: cannot read the screen back: {e}");
                    Pixels::Failed
                }
            };
        }
        self.first = None;
        match &self.pixels {
            Pixels::Ready(b) => Some(b),
            Pixels::Reading(_) | Pixels::Failed => None,
        }
    }

    /// The pixels around `at`, the pixel under it in the middle; `None` without pixels.
    /// Those read ahead for the point the picker opened at serve it while the desktop's
    /// are still on their way, so it never waits for them.
    fn cells(&mut self, at: Point) -> Option<Bitmap> {
        if let (Some((p, cells)), Pixels::Reading(_)) = (&self.first, &self.pixels)
            && *p == at
        {
            return Some(cells.clone());
        }
        let origin = self.origin;
        let source = self.pixels()?;
        Some(cells_around(source, origin, at))
    }

    /// The pointer is at `at` on the screen (`None`: on the bar, or gone): the magnifier
    /// follows it. True when the magnifier moved, appeared, went or shows other pixels.
    pub(crate) fn follow(&mut self, at: Option<Point>, layout: &Layout) -> bool {
        let next = at.and_then(|at| {
            let cells = self.cells(at)?;
            let m = layout.nearest(at);
            Some((magnifier(at, m.bounds, m.scale_percent), cells))
        });
        let changed = next != self.shown;
        if self.shown.is_none() && next.is_some() {
            // Its first appearance only: set again while shown, it stays as it is.
            self.entrance.set(true, Instant::now());
        }
        self.shown = next;
        changed
    }

    /// A click (or Enter) with the pointer at `at`: the colour there is fixed. True when
    /// the colour on the bar changed.
    pub(crate) fn fix(&mut self, at: Point) -> bool {
        let Some(cells) = self.cells(at) else {
            return false;
        };
        let c = centre(&cells);
        if c[3] == 0 {
            return false;
        }
        let changed = c != self.color;
        self.color = c;
        changed
    }

    /// The magnifier as the overlay paints it at `now`, while it shows.
    pub(crate) fn view(&self, now: Instant) -> Option<MagnifierView<'_>> {
        let opacity = self.entrance.at(now).map_or(1.0, |a| a.opacity);
        self.shown.as_ref().map(|(m, cells)| MagnifierView {
            magnifier: *m,
            cells: Cells::Pixels(cells),
            readout: Readout::Colour,
            opacity,
        })
    }

    /// Whether the magnifier still fades in at `now`: it needs a frame at every refresh.
    pub(crate) fn magnifier_moving(&self, now: Instant) -> bool {
        self.shown.is_some() && self.entrance.running(now)
    }

    /// Whether the whole desktop's pixels are in memory (not still on their way).
    #[cfg(test)]
    pub(crate) fn desktop_in(&self) -> bool {
        matches!(self.pixels, Pixels::Ready(_))
    }

    /// The colour's value as the bar shows it, or `None` without a colour.
    pub(crate) fn value(&self) -> Option<String> {
        (self.color[3] > 0).then(|| self.format.text(self.color))
    }
}

/// The pixel in the middle of `cells`.
fn centre(cells: &Bitmap) -> [u8; 4] {
    cells
        .pixel(cells.size.w / 2, cells.size.h / 2)
        .unwrap_or_default()
}

/// The [`MAGNIFIER_CELLS`]² pixels of `frozen` around `at` (as [`cells_around`] gives
/// them), read back from the graphics card and waited for; `None` when they cannot be read.
fn read_around(frozen: &Frozen, layout: &Layout, at: Point) -> Option<Bitmap> {
    let half = (MAGNIFIER_CELLS / 2) as i32;
    let around = Rect {
        left: at.x - half,
        top: at.y - half,
        right: at.x + half + 1,
        bottom: at.y + half + 1,
    };
    let part = around.intersect(&layout.virtual_bounds())?;
    let picture = start_read(frozen, &Region::Rect(part))
        .and_then(|mut r| r.wait())
        .inspect_err(|e| warn!("colour picker: cannot read the pixels at the pointer: {e}"))
        .ok()?;
    let origin = Point {
        x: part.left,
        y: part.top,
    };
    Some(cells_around(&picture.bitmap, origin, at))
}

fn read(frozen: &Frozen, bounds: Rect) -> Pixels {
    match start_read(frozen, &Region::Rect(bounds)) {
        Ok(r) => Pixels::Reading(r),
        Err(e) => {
            warn!("colour picker: cannot read the screen back: {e}");
            Pixels::Failed
        }
    }
}

// ---------- The picker's bar, the overlay's and the editor's ----------
//
// Both windows show the same bar ([`snip_render::color_picker_bar`]; the editor's placed by
// [`snip_render::editor_picker_bar`]) and these functions run it in both, so it looks and
// answers the same in each.

/// The picker's bar `fresh`, made again for `color`, `format` and "Copy on click" (`on`),
/// with the buttons' looks of `old`, the bar it replaces: a value that changed format, or
/// that can now be clicked, starts at rest; the toggle shows `on`. A bar of other buttons
/// keeps none.
pub(crate) fn bar_again(
    old: &Bar,
    fresh: Bar,
    color: [u8; 4],
    format: ColorFormat,
    on: bool,
) -> Bar {
    if old.controls.len() != fresh.controls.len() {
        return fresh;
    }
    let mut b = fresh.with_states_of(old);
    let value = format.value_id();
    if let Some(c) = b.controls.iter_mut().find(|c| c.id == value) {
        if color[3] == 0 {
            c.state = ControlState::Disabled;
        } else if c.state == ControlState::Disabled {
            c.state = ControlState::Normal;
        }
    }
    if let Some(c) = b
        .controls
        .iter_mut()
        .find(|c| c.id == ControlId::CopyOnClick)
    {
        if on {
            c.state = ControlState::Checked;
        } else if c.state == ControlState::Checked {
            c.state = ControlState::Normal;
        }
    }
    b
}

/// The format "Copy on click" copies in: the setting's, or with `last` the format of the
/// value last copied by hand from the bar (`last_copied`).
pub(crate) fn copy_format(setting: PickerCopyFormat, last_copied: ColorFormat) -> ColorFormat {
    match setting {
        PickerCopyFormat::Last => last_copied,
        PickerCopyFormat::Hex => ColorFormat::Hex,
        PickerCopyFormat::Rgb => ColorFormat::Rgb,
    }
}

/// What a key did on the picker's bar ([`bar_key`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BarKey {
    /// Not one of the bar's keys.
    NotMine,
    /// The bar used it (its menu or its focus changed): paint it again.
    Used,
    /// A button or a menu item acts.
    Activate(ControlId),
    /// Enter with no button focused: the colour under the pointer is picked ("Press
    /// "Enter" to select a colour").
    Pick,
    /// Esc with the menu closed: Back.
    Back,
}

/// Virtual-key `vk` (`shift` and `alt` held or not) on the picker's `bar`, keyboard focus
/// on `focus`: Esc closes its menu, else goes Back; Enter picks the colour under the
/// pointer unless a button has the focus (Space or Enter then acts on it, a drop-down's
/// opening its menu); Alt+Down opens or closes the focused drop-down's menu; the arrows
/// move in the open menu; Tab and Shift+Tab move the focus. Other keys are not the bar's.
pub(crate) fn bar_key(
    bar: &mut Bar,
    focus: &mut Option<ControlId>,
    vk: u16,
    shift: bool,
    alt: bool,
) -> BarKey {
    let response = |r: BarResponse| match r {
        BarResponse::Activated(id) => BarKey::Activate(id),
        BarResponse::Handled | BarResponse::Ignored => BarKey::Used,
    };
    let menu_open = bar.menu_open();
    match vk {
        v if v == VK_ESCAPE.0 => {
            if menu_open {
                bar.key(*focus, MenuKey::Escape);
                BarKey::Used
            } else {
                BarKey::Back
            }
        }
        v if v == VK_RETURN.0 || v == VK_SPACE.0 => {
            let key = if v == VK_RETURN.0 {
                MenuKey::Enter
            } else {
                MenuKey::Space
            };
            if menu_open || focus.is_some_and(|f| bar.is_dropdown(f)) {
                response(bar.key(*focus, key))
            } else if let Some(id) = *focus {
                BarKey::Activate(id)
            } else if key == MenuKey::Enter {
                BarKey::Pick
            } else {
                BarKey::Used
            }
        }
        v if v == VK_DOWN.0 && alt => response(bar.key(*focus, MenuKey::AltDown)),
        v if (v == VK_UP.0 || v == VK_DOWN.0) && menu_open => {
            let key = if v == VK_UP.0 {
                MenuKey::Up
            } else {
                MenuKey::Down
            };
            bar.key(*focus, key);
            BarKey::Used
        }
        v if v == VK_TAB.0 => {
            *focus = Some(bar.next_focus(*focus, shift));
            BarKey::Used
        }
        _ => BarKey::NotMine,
    }
}
