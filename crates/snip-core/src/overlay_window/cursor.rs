//! The pointer's shape.

use super::*;

impl State {
    /// Sets the pointer's shape for where it is (see [`pointer_shape`]) and returns it; `None`
    /// when the overlay is closed or the shape could not be loaded.
    pub(super) fn set_cursor(&self) -> Option<Shape> {
        self.set_cursor_at((self.pointer_now)())
    }

    /// Sets the pointer's shape for `p` without re-querying `GetCursorPos`.
    pub(super) fn set_cursor_at(&self, p: Option<Point>) -> Option<Shape> {
        let shape = self.shape_at(p)?;
        self.apply_cursor(shape)
    }

    /// Whether the first frame's selection can change the pointer's shape: Full Screen with
    /// a selection that stays (Quick markup, combined capture, Record's Start bar) selects
    /// the monitor under the pointer then, which brings its handles and its toolbar.
    pub(super) fn first_frame_sets_shape(&self, mode: Mode) -> bool {
        mode == Mode::FullScreen
            && self.session.as_ref().is_some_and(|s| {
                s.keeps_selection() || matches!(s.mode, SessionMode::Record { .. })
            })
    }

    pub(super) fn apply_cursor(&self, shape: Shape) -> Option<Shape> {
        let cursor = system_cursor(shape)?;
        (self.apply_system_cursor)(cursor);
        self.cursor_set.set(Some(shape));
        Some(shape)
    }

    /// The pointer's shape for where it is now, `None` when the overlay is closed.
    pub(super) fn shape_here(&self) -> Option<Shape> {
        self.shape_at((self.pointer_now)())
    }

    /// Whether Scan text's (or Text extractor's) recognised words are currently shown and
    /// interactive on the overlay.
    fn words_interactive(s: &Session) -> bool {
        !s.is_picker() && s.markup.scan_text_on() && (!s.is_extractor() || s.extraction.shown)
    }

    pub(super) fn word_point(
        s: &Session,
        p: Point,
        over_chip: impl FnOnce() -> bool,
    ) -> Option<PointF> {
        if !Self::words_interactive(s) || over_controls(s, p) || over_chip() {
            return None;
        }
        s.selection
            .region()
            .map(Region::bounds)?
            .contains(p)
            .then_some(PointF {
                x: p.x as f32,
                y: p.y as f32,
            })
    }

    /// The recognised word under `p` (virtual-desktop pixels) when words are interactive and
    /// `p` is inside the selection, not over any control or QR chip.
    fn word_at_pointer(&self, s: &Session, p: Point) -> Option<snip_text::WordIndex> {
        let at = Self::word_point(s, p, || chip_at(s, p).is_some())?;
        s.scan.shared.word_under(&self.text, at)
    }

    /// The pointer's shape at `p` (`None`: unknown), `None` when the overlay is closed.
    pub(super) fn shape_at(&self, p: Option<Point>) -> Option<Shape> {
        use crate::markup::LabelCursor;
        let s = self.session.as_ref()?;
        if let Some(cursor) = s.markup.held_label_cursor() {
            return Some(match cursor {
                LabelCursor::Text => Shape::IBeam,
                LabelCursor::Handle(h) => pointer_shape(false, Some(h), false),
            });
        }
        let on_controls = p.is_some_and(|p| over_controls(s, p));
        let handle = if on_controls || s.is_picker() {
            None
        } else {
            p.and_then(|p| s.selection.handle_at(p))
        };
        // With a drawing tool the inside of the selection draws: the arrow shows where ink
        // lands (its tip). With something drawn the inside does not move: the arrow too.
        let locked = p.is_some_and(|p| locks_move(s, p));
        let selects_text = s.markup.scan_text_on();
        if !on_controls
            && s.markup.editing_label()
            && let Some(at) = p
            && let Some(grip) = s.markup.label_handle(PointF {
                x: at.x as f32 + 0.5,
                y: at.y as f32 + 0.5,
            })
        {
            return Some(pointer_shape(false, Some(grip), false));
        }
        if !selects_text
            && !on_controls
            && !s.is_recording()
            && handle == Some(Handle::Body)
            && s.markup.tools.tool() == snip_draw::Tool::Text
        {
            return Some(Shape::IBeam);
        }
        let handle = handle.filter(|h| {
            !(*h == Handle::Body
                && ((!s.is_recording() && (s.markup.drawing_tool() || selects_text)) || locked))
        });
        if handle.is_none() && !on_controls {
            let dragging_text = Self::words_interactive(s) && s.markup.selecting_text();
            if dragging_text || p.is_some_and(|p| self.word_at_pointer(s, p).is_some()) {
                return Some(Shape::IBeam);
            }
        }
        let starts = p.is_some_and(|p| !on_controls && press_starts_selection(s, p));
        Some(pointer_shape(on_controls, handle, starts))
    }

    /// Sets the shape again after something changed under a pointer that may not move (the
    /// toolbar appears, the selection or the menu changes), when the pointer is on one of these
    /// windows and no button is held: WM_SETCURSOR only comes with the next mouse move. While
    /// a button is held, the shape stays as it was at the press, as with capture. When the
    /// shape for where the pointer is has not changed, nothing is asked of Windows: most
    /// redraws (a hover, an animation) leave it. Before the opening has set a shape there is
    /// none to refresh: it does so itself, once.
    pub(super) fn refresh_cursor(&self) {
        let Some(s) = &self.session else { return };
        if s.press.is_some() || self.cursor_set.get().is_none() {
            return;
        }
        let Some(p) = s.last_pointer.or_else(self.pointer_now) else {
            return;
        };
        let Some(shape) = self.shape_at(Some(p)) else {
            return;
        };
        if self.cursor_set.get() == Some(shape) {
            return;
        }
        let under = (self.window_at)(p);
        if self.windows.iter().any(|w| w.hwnd == under) {
            self.apply_cursor(shape);
        }
    }
}

/// The pointer's shapes on the overlay: Windows' own, as Snipping Tool's overlay shows
/// (its cross, the arrow, resize and move pointers).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Shape {
    Arrow,
    /// Windows' precision-select cross (`IDC_CROSS`), where a press starts a selection.
    Cross,
    /// Windows' text-select I-beam (`IDC_IBEAM`), over a recognised word or while dragging text.
    IBeam,
    SizeNs,
    SizeWe,
    SizeNesw,
    SizeNwse,
    SizeAll,
}

impl Shape {
    /// For the log.
    pub(super) fn name(self) -> &'static str {
        match self {
            Shape::Arrow => "arrow",
            Shape::Cross => "cross",
            Shape::IBeam => "ibeam",
            Shape::SizeNs => "size-ns",
            Shape::SizeWe => "size-we",
            Shape::SizeNesw => "size-nesw",
            Shape::SizeNwse => "size-nwse",
            Shape::SizeAll => "size-all",
        }
    }
}

/// The shape for a pointer over the bar, the toolbar or the open menu (`on_controls`), or else
/// over the selected rectangle's `handle`, or where a press would start a selection
/// (`starts`, [`press_starts_selection`]): the arrow on the controls, a resize pointer on an
/// edge or corner, the move pointer inside the selection, the cross where a press starts a
/// selection, and the arrow anywhere else (outside a selection with a drawing on it: the
/// press there is held back).
fn pointer_shape(on_controls: bool, handle: Option<Handle>, starts: bool) -> Shape {
    if on_controls {
        return Shape::Arrow;
    }
    match handle {
        None if starts => Shape::Cross,
        None => Shape::Arrow,
        Some(Handle::N | Handle::S) => Shape::SizeNs,
        Some(Handle::E | Handle::W) => Shape::SizeWe,
        Some(Handle::NE | Handle::SW) => Shape::SizeNesw,
        Some(Handle::NW | Handle::SE) => Shape::SizeNwse,
        Some(Handle::Body) => Shape::SizeAll,
    }
}

/// Windows' cursor for `shape` (shared, never destroyed), or `None` if it cannot be loaded.
/// Cache once per shape so the first show loads just the shape it needs
/// and `WM_SETCURSOR` at 1-8 kHz never repeats `LoadCursorW`.
pub(super) fn system_cursor(shape: Shape) -> Option<HCURSOR> {
    static CACHE: [OnceLock<isize>; 8] = [const { OnceLock::new() }; 8];
    let raw = cursor_handle(shape, &CACHE, |id| {
        // SAFETY: shared system cursors; plain calls; handles live for the process.
        unsafe { LoadCursorW(None, id) }.map_or(0, |h| h.0 as isize)
    });
    (raw != 0).then_some(HCURSOR(raw as *mut core::ffi::c_void))
}

fn cursor_handle(
    shape: Shape,
    cache: &[OnceLock<isize>; 8],
    load: impl FnOnce(PCWSTR) -> isize,
) -> isize {
    const IDS: [PCWSTR; 8] = [
        IDC_ARROW,
        IDC_CROSS,
        IDC_IBEAM,
        IDC_SIZENS,
        IDC_SIZEWE,
        IDC_SIZENESW,
        IDC_SIZENWSE,
        IDC_SIZEALL,
    ];
    let idx = shape as usize;
    *cache[idx].get_or_init(|| load(IDS[idx]))
}

/// Calls Win32 `SetCursor` with a shared system cursor handle.
pub(super) fn apply_system_cursor_win32(cursor: HCURSOR) {
    // SAFETY: a shared system cursor; plain call.
    unsafe {
        SetCursor(Some(cursor));
    }
}
