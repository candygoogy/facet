//! The Direct2D renderer, the control set, the capture bar and the overlay.
//!
//! [`Renderer`] owns the Direct3D 11 device, kept from start-up (feasibility F2), with
//! Direct2D and DirectWrite on top. It paints into [`Target`]s: off-screen bitmaps, or a
//! window's swap chain. Painting goes through a [`Painter`], in physical pixels.
//!
//! Pictures to draw are [`Image`]s, made once from a CPU [`snip_geometry::Bitmap`]
//! ([`Renderer::image`]) or from a texture on the renderer's device, such as the frozen
//! screen ([`Renderer::texture_image`]), and drawn with [`Painter::bitmap`].
//!
//! The windows that show what it paints are built from [`window`]'s kit.
//!
//! With the `test-support` feature: [`assert_picture`] and [`Renderer::simulate_device_lost`].

mod backdrop;
pub mod contrast;
mod controls;
mod draw;
mod drr;
mod easing;
mod flatten;
pub mod frame;
#[cfg(any(test, feature = "test-support"))]
mod last_frame;
mod overlay;
mod painter;
#[cfg(feature = "test-support")]
#[allow(
    clippy::panic,
    reason = "test support: a failed picture comparison fails the test"
)]
mod picture_test;
mod pin_chrome;
mod pin_layer;
mod renderer;
pub mod window;

pub use backdrop::{
    DIM_DARK_CENTER, DIM_LIGHT_CENTER, DIM_RGB, DIM_VIGNETTE_BOOST, VIGNETTE_SIZE, dim_bgra,
    dim_edge, dim_for_theme, vignette_alpha, vignette_bitmap, vignette_t,
};
pub use controls::preview::{
    CLIP_COPY, CLIP_FOLDER, CLIP_OPEN, CLIP_SAVED_LINE, CLIP_SAVED_TITLE, CLOSE_NAME, ClipWarning,
    MARKUP_AND_SHARE, PICTURE_DESCRIPTION, PREVIEW_BLEND, PreviewAction, PreviewBlend,
    PreviewButton, PreviewLayout, PreviewLooks, PreviewNote, PreviewView, SAVE_ELSEWHERE, Surface,
    clip_saved_lines, cover, fit_clip_lines, message_lines, paint_preview,
    paint_preview_picture_in, paint_preview_replacing, preview_announcement, preview_layout,
    preview_lines, preview_rect, preview_text_fits, replace_progress, tallest_preview_rect,
    thumbnail, thumbnail_with_strip,
};
pub use controls::toast::{
    BAR_TOAST_GAP_DIP, BarToast, HIDES_ITSELF_TEXT, NO_WINDOWS_TEXT, TOAST_ENTER_DIP,
    TOAST_ENTER_FADE, TOAST_ENTER_MOVE, TOAST_LEAVE, TOAST_TEXT, TOAST_TEXT_COLOUR,
    TOAST_TEXT_NO_PICTURE, TOAST_TEXT_PINNED, TOAST_TEXT_PNG_FILE, TOAST_TEXT_SAVED,
    TOAST_TEXT_TEXT, TOAST_TEXT_WINDOW, ToastAnchor, ToastColour, ToastKind, ToastLayout,
    ToastMessage, ToastSays, ToastSide, ToastText, ToastView, bar_toast, bar_toast_rect,
    bar_toast_replaced, hidden_window_name, hides_itself_line, kept_line, lasting_toast_clock,
    measure_toast_text, paint_bar_toast, paint_bar_toast_replacing, paint_toast,
    paint_toast_surface, toast_gone, toast_layout, toast_leaves, toast_message_width, toast_motion,
    toast_moving, toast_rect, toast_side, toast_text, toast_text_width,
};
pub use controls::{
    Appear, Appearing, BAR, BLEND, Bar, BarAnimations, BarResponse, Behind, Blend, CLOSE,
    COMMAND_MENU_OPEN, COMMAND_ROW_DIP, COPIED_GLYPH, COPIED_IN, COPIED_OUT, COPIED_SHOWS,
    COPIED_TIP, CaptionCommand, Category, Cells, Chip, ChipAnimations, ColorFormat, Control,
    ControlId, ControlState, CopiedCheck, CopyFade, CopyFades, CropLook, CropMotion, Crumb, DIALOG,
    Entrance, ExtractorGlow, FLYOUT, FLYOUT_OPEN, FLYOUT_SLIDE_DIP, Flyout, FlyoutKind,
    FormatAction, FormatBar, FormatMenu, GLOW_FADE, GLOW_TURN_DEG_PER_MS, GLOW_WIDEST_DIP,
    Highlights, HintOpacity, KeyMatch, KeyTip, KeyTips, LENS, LENS_SIDE_DIP, LENS_ZOOM, LOUPE,
    Lens, LensLook, LensMotion, LensView, LensZoom, LightFade, LineOpacity, MAGNIFIER_CELLS,
    MAGNIFIER_FLIP, MARKS_EXIT_MS, MARKS_FADE, MARKS_GROW, MENU, MORPH, MOVING_FADE, Magnifier,
    MagnifierGlide, MagnifierView, MarksGhost, Menu, MenuKey, Morph, Motion, Presence, QUICK_LEAVE,
    RECORD_MORPH_MS, Readout, RecordAction, RecordMorph, START_OVER_AGAIN_HINT, START_OVER_HINT,
    SelectionAnimations, SelectionMotion, Slider, Spring, StripMorph, TEXT_LAYER_REACH_PX, TIP,
    TextMenuItem, TextMenuKind, TextTools, ToolKeys, ToolbarKind, Tooltip, UNFOLD, WordLines,
    WordRange, ZOOM_SLIDER_END, ZoneLineView, access_keys, appear_curves, appear_out_px,
    bar_appearing, bar_key_tips, capture_bar, cells_around, chip_tooltip, color_picker_bar,
    color_picker_bar_for, command_row, command_row_dividers, command_row_min_height,
    command_row_min_width, confirms_copy, conic_colour, crop_marks_reach, crop_toolbar,
    editor_picker_bar, extractor_bar, extractor_glow, flyout, flyout_offset, flyout_opening,
    format_hex, format_rgb, glow_colour, hint_at_zone, hint_beside, hint_runs_width,
    hint_text_width, lens, magnifier, marks_leave, markup_toolbar, markup_toolbar_with_pin,
    menu_keys, paint_bar, paint_bar_with, paint_canvas, paint_canvas_faded, paint_chip,
    paint_chip_with, paint_command_row, paint_crop, paint_crop_with, paint_flyout,
    paint_flyout_with, paint_key_tips, paint_magnifier, paint_picture_edge,
    paint_picture_edge_faded, paint_picture_shadow, paint_text_layer, paint_text_layer_faded,
    paint_tooltip, paint_tooltip_tabular, paint_tooltip_with, pin_rect_at_zone, place_qr_row,
    place_toolbar, position_text, prepare_hint, qr_chip, quick_leave, record_morph_share,
    selection_strip, text_menu, tooltip_above, tooltip_for,
};
pub use controls::{
    BORDER_DIP, BORDER_FADE_MS, BORDER_REACH_PX, COUNTDOWN_DISC_DIP, COUNTDOWN_SECONDS,
    CountdownFrame, MicMeter, PULSE_FRAME_MS, RECORD_BAR_NAME, RecMic, RecordBarState,
    RecordBarView, StartBarState, border_opacity, border_rect, countdown_frame, countdown_leave,
    countdown_rect, countdown_zero, format_elapsed, meter_follow, mic_cell, mic_share,
    paint_border, paint_countdown, paint_mic_cell, paint_record_bar, paint_time_slot,
    paused_word_share, record_bar, record_dot, size_text, start_bar, start_size,
    time_slot_repaint_ms,
};
pub use controls::{
    BUTTON_BLEND, BarLooks, FlyoutLooks, KNOB_MORPH, KNOB_SLIDE, Looks, Pace, RING_FADE, ROW_FADE,
    SEGMENT_GLIDE, ScalarBlend, SwitchMotion, button_pace, row_pace, same_flyout, segment_glide,
    thumb_centre_dip,
};
pub use controls::{
    CLIP_DELETE_FOR_GOOD, CLIP_ROW_DIP, ClipBarState, ClipLook, GIF_TOO_LONG_MESSAGE,
    GIF_TOO_LONG_TITLE, GIF_WIDTHS, GifPanelState, TimelineBar, TimelineView, VolumeFlyout,
    clip_bar, clip_label, format_exact, format_size, gif_panel, gif_too_long_dialog,
    paint_clip_bar, paint_gif_panel, paint_gif_too_long_dialog, paint_timeline_bar,
    paint_volume_flyout, timeline_bar, volume_flyout,
};
pub use controls::{DialogContent, SwitchLook, content_dialog, paint_content_dialog};
/// The bars' popup slide, for the video helper's record bar.
pub use controls::{
    FrameItem, FramePanel, FrameSlider, PanelLayout, SpotItem, SpotPanel, TOOLBAR_SLIDE_DIP,
};
pub use controls::{
    GAME_HUD_BADGE_DIP, GAME_HUD_INSET_DIP, GAME_HUD_LIVE_OPACITY, GAME_HUD_PILL_HEIGHT_DIP,
    GameHudClock, GameHudFrame, GameHudMetrics, GameHudOutcome, GameHudPhase, measure_game_hud,
    paint_game_hud, paint_game_hud_with,
};
pub use controls::{SCAN_GLOW_DELAY, glow_reach_px, paint_extractor_glow, scan_glow};
pub use controls::{
    SLOT_GLIDE_MS, glide_slot_px, record_bar_counting, record_bar_with_slot, record_slot_px,
    slot_fit_key, slot_glide_share, start_bar_with_slot, start_slot_px,
};
pub use controls::{
    TRAY_MENU_GAP_DIP, TRAY_MENU_TITLE, TrayItem, TrayKey, TrayMenu, TrayMenuContent, TrayMenuView,
    TrayResponse, paint_tray_menu, pin_opacity_thumb_state, place_tray_menu, tray_menu,
};
pub use draw::{
    Backing, PaintList, PreparedFilters, ViewTransform, annotation_width, paint_caption_frame,
    paint_document, paint_document_list, paint_list, paint_selection_frame,
};
pub use drr::{ClockBoost, disable_vblank_virtualization};
pub use easing::{
    CubicCurve, CubicPiece, accelerate, accelerate_curve, cubic_bezier, decelerate,
    decelerate_inverse, glide, glide_inverse, linear_curve, move_curve, open, open_curve,
    open_inverse, snipping_dim, snipping_dim_curve, snipping_reveal,
};
pub use flatten::{
    FlattenDrawing, Flattening, flatten, flatten_image, flatten_parts, paint_capture, painted_rows,
    ready_rows, sample_picture, start_flatten_image, start_flatten_parts, start_painted_strip,
};
#[cfg(feature = "test-support")]
pub use last_frame::assert_last_frame_is_settled;
pub use overlay::{
    Changed, ChipsView, DrawingView, ExtractorView, FRAME_REACH_PX, Footprint, HandlesTemplate,
    LinePiece, LineTemplate, MarkupView, OverlayView, SelectionDashSpec, SelectionHandlePieces,
    SelectionLineView, SelectionSnapPieces, SelectionSnapTemplate, SelectionSnapView, SnapGuides,
    TOOLBAR_GAP_DIP, TextView, UnderlayFootprint, changed_parts, chips_motion_hash, dim_alpha,
    dim_bands, footprint, handles_template, handles_template_for, line_pieces, line_template,
    motion_hash, paint_dash_strip, paint_highlight, paint_marks, paint_marks_parts, paint_overlay,
    paint_picture, paint_selection_base, paint_selection_handles, paint_selection_marks,
    paint_selection_snap, paint_underlay, paint_underlay_parts, prepare_chips, prepare_flyout,
    prepare_overlay, prepare_overlay_with, prepare_picker_overlay, prepare_toast, scan_motion_hash,
    selection_base_template, selection_base_template_for, selection_dash_pieces,
    selection_dash_spec, selection_handle_pieces, selection_line_of, selection_marks_reach,
    selection_snap_pieces, selection_snap_template, size_label_at, underlay_changed_parts,
    underlay_footprint, warm_marks, warm_up,
};
pub use painter::{
    Backdrop, Dashes, ICON_FONT, Painter, SpotlightLayer, TextAlign, TextStyle, UI_FONT,
};
pub use painter::{
    CaptionCaret, CaptionHit, CaptionMove, caption_caret, caption_fonts, caption_hit, caption_move,
    caption_size,
};
#[cfg(feature = "test-support")]
pub use picture_test::{assert_picture, write_picture};
pub use pin_chrome::{
    ChromeLook, PIN_HINT, PIN_THROUGH_TIP, PinChrome, pin_badge, pin_chrome_margin,
    pin_close_button, text_on_accent,
};
pub use pin_layer::{PinCompositorStats, PinLayer};
#[cfg(feature = "test-support")]
pub use renderer::CommitSnapshot;
pub use renderer::{
    Backend, CompositorClock, DimSet, Dot, DotOpacity, HighlightEntrance, HintLayer, HintView,
    Image, Layers, MarksSet, ReadBack, Renderer, SelectionLine, SwapSample, Target, UnderlayLayer,
    UnderlayUpdate, ZoneLine, pulse_opacity,
};

/// Counts this thread's heap allocations, for unit tests that check a frame's work makes
/// none ([`allocations::during`]).
#[cfg(test)]
pub(crate) mod allocations {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    thread_local! {
        static MADE: Cell<usize> = const { Cell::new(0) };
    }

    struct Counting;

    fn count() {
        // `try_with`: a thread being torn down has no counter left; its allocations pass.
        let _ = MADE.try_with(|n| n.set(n.get() + 1));
    }

    // SAFETY: every call goes to the system allocator unchanged; it is only counted.
    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            count();
            // SAFETY: the caller's contract, passed on.
            unsafe { System.alloc(layout) }
        }

        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            count();
            // SAFETY: as in `alloc`.
            unsafe { System.alloc_zeroed(layout) }
        }

        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            count();
            // SAFETY: as in `alloc`.
            unsafe { System.realloc(ptr, layout, new_size) }
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            // SAFETY: as in `alloc`.
            unsafe { System.dealloc(ptr, layout) }
        }
    }

    #[global_allocator]
    static COUNTING: Counting = Counting;

    /// How many heap allocations this thread made while `f` ran.
    pub(crate) fn during(f: impl FnOnce()) -> usize {
        let before = MADE.with(Cell::get);
        f();
        MADE.with(Cell::get) - before
    }
}
