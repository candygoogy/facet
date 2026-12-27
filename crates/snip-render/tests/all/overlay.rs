//! Overlay painting: pictures of a selection on a synthetic pattern.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

use snip_geometry::{
    Bitmap, Layout, Mode, Monitor, MonitorId, Outcome, Point, Pointer, Rect, Region, Selection,
    Size, WindowInfo,
};
use snip_render::{
    Backdrop, Backend, Bar, ControlId, DIM_RGB, Image, LinePiece, MarkupView, Motion, OverlayView,
    Painter, Renderer, START_OVER_HINT, assert_picture, bar_key_tips, capture_bar, dim_bands,
    dim_edge, dim_for_theme, handles_template_for, hint_beside, hint_text_width, line_pieces,
    paint_dash_strip, paint_marks, paint_overlay, paint_picture, paint_selection_base,
    paint_selection_handles, paint_selection_snap, paint_underlay, prepare_overlay,
    selection_base_template_for, selection_dash_pieces, selection_dash_spec,
    selection_handle_pieces, selection_line_of, selection_snap_pieces, selection_snap_template,
    selection_strip, vignette_alpha,
};

use crate::common::{default_accent, paint_offscreen, rect, write_readme_still};

const MONITOR: Rect = Rect {
    left: 0,
    top: 0,
    right: 800,
    bottom: 600,
};

/// A made-up desktop, never a capture: a blue-green gradient with two "windows".
fn pattern() -> Bitmap {
    let mut b = Bitmap::new(Size { w: 800, h: 600 });
    let windows = [
        (
            Rect {
                left: 60,
                top: 160,
                right: 460,
                bottom: 520,
            },
            [0xf3, 0xf3, 0xf3],
        ),
        (
            Rect {
                left: 360,
                top: 60,
                right: 740,
                bottom: 360,
            },
            [0x20, 0x20, 0x20],
        ),
    ];
    for y in 0..600u32 {
        for x in 0..800u32 {
            let p = Point {
                x: x as i32,
                y: y as i32,
            };
            let mut rgb = [
                (40 + x * 60 / 800) as u8,
                (90 + y * 80 / 600) as u8,
                (150 + x * 60 / 800) as u8,
            ];
            for (w, colour) in windows {
                if w.contains(p) {
                    rgb = if p.y < w.top + 32 {
                        [0xd0, 0xb8, 0xa0]
                    } else if (p.y - w.top) % 24 == 12 && p.x > w.left + 24 && p.x < w.right - 60 {
                        [0x80, 0x80, 0x80]
                    } else {
                        colour
                    };
                }
            }
            let at = ((y * 800 + x) * 4) as usize;
            b.bgra[at..at + 4].copy_from_slice(&[rgb[2], rgb[1], rgb[0], 0xff]);
        }
    }
    b
}

/// A fresh paint of the closing overlay at the given dim, without rebuilding the selection.
fn painted_exit(r: &Renderer, image: &Image, view: &OverlayView<'_>, dim: f32) -> Bitmap {
    let exit = OverlayView {
        dim,
        exiting: true,
        backdrop: &Backdrop::new(0.6),
        size_label: view.size_label.clone(),
        ..*view
    };
    paint(r, view.monitor, |p| paint_overlay(p, image, &exit))
}

/// What `f` paints on a target the size of `monitor`, in virtual-desktop coordinates.
fn paint(r: &Renderer, monitor: Rect, f: impl FnOnce(&mut Painter<'_>)) -> Bitmap {
    let mut t = r.offscreen(monitor.size()).unwrap();
    paint_into(&mut t, monitor, f)
}

/// Paints `f` into an existing offscreen target in virtual-desktop coordinates.
fn paint_into(
    t: &mut snip_render::Target,
    monitor: Rect,
    f: impl FnOnce(&mut Painter<'_>),
) -> Bitmap {
    let mut p = t.begin().unwrap();
    p.translate(-monitor.left as f32, -monitor.top as f32, f);
    p.finish().unwrap();
    t.read_back().unwrap()
}

/// A selected rectangle with its strip, size label and capture bar.
fn with_selected<T>(
    dark: bool,
    scale_percent: u32,
    dim: f32,
    exiting: bool,
    f: impl FnOnce(&Renderer, &Image, &OverlayView<'_>) -> T,
) -> T {
    let accent = [0xd4, 0x78, 0x00, 0xff];
    with_selected_accent(dark, scale_percent, dim, exiting, accent, f)
}

/// [`with_selected`] with the accent `accent`.
fn with_selected_accent<T>(
    dark: bool,
    scale_percent: u32,
    dim: f32,
    exiting: bool,
    accent: [u8; 4],
    f: impl FnOnce(&Renderer, &Image, &OverlayView<'_>) -> T,
) -> T {
    let monitor = Monitor {
        id: MonitorId(1),
        bounds: MONITOR,
        scale_percent,
        hdr: false,
    };
    let layout = Layout::new(vec![monitor.clone()]).unwrap();
    let mut selection = Selection::new(Mode::Rectangle, layout, Vec::new(), 8);
    selection.on_pointer(Pointer::Down(Point { x: 100, y: 100 }));
    selection.on_pointer(Pointer::Move(Point { x: 400, y: 300 }));
    let outcome = selection.on_pointer(Pointer::Up(Point { x: 400, y: 300 }));
    assert!(matches!(outcome, Outcome::Selected(_)), "{outcome:?}");
    let bar = capture_bar(&monitor, Mode::Rectangle, true, false, false, false);
    let strip = selection_strip(
        &monitor,
        Rect {
            left: 100,
            top: 100,
            right: 401,
            bottom: 301,
        },
    );
    let r = Renderer::new(Backend::Software).unwrap();
    let image = r.image(&pattern()).unwrap();
    let view = OverlayView {
        selection: &selection,
        bar: &bar,
        strip: Some(&strip),
        focus: None,
        monitor: MONITOR,
        dim,
        size_label: Some(snip_render::size_text(snip_geometry::Size {
            w: 301,
            h: 201,
        })),
        dark,
        accent,
        motion: Motion::settled(),
        backdrop: &Backdrop::new(0.6),
        transparency: true,
        exiting,
        markup: MarkupView::default(),
    };
    f(&r, &image, &view)
}

/// The README's stills `docs\images\selection-{dark,light}.png`: the scene of
/// [`overlay_pictures`] in the app's real accent. How to regenerate: see
/// [`write_readme_still`].
#[test]
#[ignore = "writes docs/images with SNIP_README_STILLS=1"]
fn readme_stills_selection() {
    for (dark, theme) in [(true, "dark"), (false, "light")] {
        let still = with_selected_accent(
            dark,
            100,
            0.6,
            false,
            default_accent(dark),
            |r, image, view| paint(r, view.monitor, |p| paint_overlay(p, image, view)),
        );
        write_readme_still(&format!("selection-{theme}"), &still);
    }
}

#[test]
fn overlay_pictures() {
    let original = pattern();
    // Check the direct paint against both its reference and the composed layers.
    for (name, dark, scale) in [
        ("overlay-selected", true, 100),
        ("overlay-selected-light", false, 100),
        ("overlay-selected-150", true, 150),
    ] {
        with_selected(dark, scale, 0.6, false, |r, image, view| {
            let whole = paint(r, view.monitor, |p| paint_overlay(p, image, view));
            assert_eq!(whole.pixel(250, 200), original.pixel(250, 200), "{name}");
            assert_ne!(whole.pixel(700, 500), original.pixel(700, 500), "{name}");
            assert_picture(name, &whole);
            let d = compare_layers(r, image, view, &whole);
            assert!(d <= 2, "{name}: layers off by {d}");
        });
    }
}

/// Closing, the overlay paints only the frozen picture and the dim.
#[test]
fn the_exit_paints_no_marks_labels_or_bars() {
    with_selected(true, 100, 0.0, true, |r, image, view| {
        let faded = painted_exit(r, image, view, 0.0);
        let original = pattern();
        assert!(
            faded.bgra == original.bgra,
            "something besides the picture was painted"
        );
        // Halfway, the selection is still undimmed and the rest dimmed.
        let half = painted_exit(r, image, view, 0.3);
        assert_eq!(half.pixel(250, 200), original.pixel(250, 200));
        assert_ne!(half.pixel(700, 500), original.pixel(700, 500));
    });
}

/// Window mode's notice that there is no window to pick, under `bar` on `monitor` at
/// `scale`, `t` ms after it appeared ([`snip_render::lasting_toast_clock`]).
fn notice_at(
    r: &Renderer,
    bar: &Bar,
    monitor: Rect,
    scale: u32,
    t: u64,
) -> snip_render::BarToast<'static> {
    let text = snip_render::measure_toast_text(r, snip_render::NO_WINDOWS_TEXT, scale).unwrap();
    let anchor = snip_render::ToastAnchor {
        bar: bar.rect,
        side: snip_render::toast_side(bar.rect, None, monitor, scale, text),
    };
    let message = snip_render::ToastMessage {
        kind: snip_render::ToastKind::Note,
        text: snip_render::NO_WINDOWS_TEXT,
    };
    let (since, dismissed) =
        snip_render::lasting_toast_clock(std::time::Duration::from_millis(t), None);
    snip_render::bar_toast(
        anchor, message, text, monitor, scale, since, dismissed, true,
    )
    .unwrap()
}

/// The capture overlay in Window mode with no window to pick, at `scale` on [`MONITOR`],
/// its look `dark`, acrylic with `transparency`, handed to `f`.
fn with_no_windows<T>(
    dark: bool,
    scale: u32,
    transparency: bool,
    f: impl FnOnce(&Renderer, &Image, &OverlayView<'_>) -> T,
) -> T {
    let monitor = Monitor {
        id: MonitorId(1),
        bounds: MONITOR,
        scale_percent: scale,
        hdr: false,
    };
    let layout = Layout::new(vec![monitor.clone()]).unwrap();
    let selection = Selection::new(Mode::Window, layout, Vec::new(), 8);
    let bar = capture_bar(&monitor, Mode::Window, true, false, false, false);
    let r = Renderer::new(Backend::Software).unwrap();
    let image = r.image(&pattern()).unwrap();
    let view = OverlayView {
        selection: &selection,
        bar: &bar,
        strip: None,
        focus: None,
        monitor: MONITOR,
        dim: 0.6,
        size_label: None,
        dark,
        accent: [0xd4, 0x78, 0x00, 0xff],
        motion: Motion::settled(),
        backdrop: &Backdrop::new(0.6),
        transparency,
        exiting: false,
        markup: MarkupView::default(),
    };
    f(&r, &image, &view)
}

/// "There are no windows to select" is the toast: the same panel, text, padding and the
/// note's icon, in the toast's place under the capture bar (8 DIPs under it, centred).
/// Painted as the notice or as a toast, it is the same pixels.
#[test]
fn the_no_windows_notice_is_the_toast_under_the_capture_bar() {
    for (dark, theme) in [(false, "light"), (true, "dark")] {
        with_no_windows(dark, 150, true, |r, image, view| {
            let bar = view.bar.rect;
            let notice = notice_at(r, view.bar, MONITOR, 150, 60_000);
            assert_eq!(notice.message.kind, snip_render::ToastKind::Note);
            assert_eq!(notice.anchor.side, snip_render::ToastSide::Below);
            assert_eq!((notice.offset, notice.opacity), (0, 255));
            assert_eq!(notice.rest.top, bar.bottom + 12);
            assert_eq!(notice.rest.height(), 60);
            assert!((notice.rest.left + notice.rest.right - bar.left - bar.right).abs() <= 1);
            let as_notice = OverlayView {
                markup: MarkupView {
                    notice: Some(notice),
                    ..MarkupView::default()
                },
                ..with_toast(view, None)
            };
            let picture = paint(r, MONITOR, |p| paint_overlay(p, image, &as_notice));
            let as_toast = with_toast(view, Some(notice));
            assert!(picture == paint(r, MONITOR, |p| paint_overlay(p, image, &as_toast)));
            let plain = paint(r, MONITOR, |p| paint_overlay(p, image, view));
            assert!(picture != plain, "{theme}");
            assert_picture(
                &format!("no-windows-{theme}"),
                &picture.crop(toast_picture_area(bar, notice.rest)).unwrap(),
            );
        });
    }
}

/// Window mode with no window to pick: the notice shows under the capture bar. With
/// Windows' "Transparency effects" off, so the bar and the notice are opaque.
#[test]
fn overlay_no_windows_picture() {
    with_no_windows(true, 100, false, |r, image, view| {
        let notice = notice_at(r, view.bar, MONITOR, 100, 60_000);
        let view = OverlayView {
            size_label: None,
            markup: MarkupView {
                notice: Some(notice),
                ..view.markup
            },
            ..*view
        };
        let picture = paint_offscreen(r, MONITOR.size(), |p| paint_overlay(p, image, &view));
        assert_picture("overlay-no-windows", &picture);
    });
}

/// A made-up desktop for the bar pictures, never a capture: soft colour fields like a
/// Windows 11 wallpaper, a window with a title bar, lines and a coloured banner, and a
/// darker band where the window's sidebar is. Dark or light.
fn desktop(size: Size, dark: bool) -> Bitmap {
    let mut b = Bitmap::new(size);
    let (w, h) = (size.w as f32, size.h as f32);
    // Wallpaper corners, `[r, g, b]`: top-left, top-right, bottom-left, bottom-right.
    let corners: [[f32; 3]; 4] = if dark {
        [
            [40.0, 70.0, 150.0],
            [30.0, 110.0, 130.0],
            [40.0, 50.0, 90.0],
            [110.0, 50.0, 140.0],
        ]
    } else {
        [
            [180.0, 205.0, 245.0],
            [190.0, 235.0, 235.0],
            [215.0, 220.0, 240.0],
            [225.0, 200.0, 240.0],
        ]
    };
    let (window, line, sidebar) = if dark {
        ([32.0, 32.0, 32.0], [58.0, 58.0, 58.0], [26.0, 26.0, 26.0])
    } else {
        (
            [243.0, 243.0, 243.0],
            [217.0, 217.0, 217.0],
            [235.0, 235.0, 235.0],
        )
    };
    for y in 0..size.h {
        for x in 0..size.w {
            let (fx, fy) = (x as f32 / w, y as f32 / h);
            let mut rgb = [0.0f32; 3];
            for (i, c) in rgb.iter_mut().enumerate() {
                let top = corners[0][i] + (corners[1][i] - corners[0][i]) * fx;
                let bottom = corners[2][i] + (corners[3][i] - corners[2][i]) * fx;
                *c = top + (bottom - top) * fy;
            }
            // The window: from 20 % across and 30 % down to the right edge and bottom.
            if fx > 0.2 && fy > 0.3 {
                rgb = window;
                let (wx, wy) = (fx - 0.2, fy - 0.3);
                if wx < 0.2 {
                    rgb = sidebar;
                    if (y % 40) < 10 && wx > 0.02 && wx < 0.15 {
                        rgb = line;
                    }
                } else if wy > 0.15 && wy < 0.5 && wx > 0.25 && wx < 0.75 {
                    // The banner: orange to pink to purple.
                    let t = (wx - 0.25) / 0.5;
                    rgb = [230.0 - 60.0 * t, 120.0 - 60.0 * t, 70.0 + 90.0 * t];
                } else if wy > 0.55 && (y % 24) < 9 && wx > 0.25 && wx < 0.7 {
                    rgb = line;
                }
            }
            let at = ((y * size.w + x) * 4) as usize;
            let [r, g, bl] = rgb.map(|c| c.round().clamp(0.0, 255.0) as u8);
            b.bgra[at..at + 4].copy_from_slice(&[bl, g, r, 0xff]);
        }
    }
    b
}

/// The accent shades the approved design uses (Windows' default blue): AccentLight2 in
/// dark mode, AccentDark1 in light mode.
fn design_accent(dark: bool) -> [u8; 4] {
    if dark {
        [0xff, 0xc2, 0x4c, 0xff]
    } else {
        [0xb8, 0x5f, 0x00, 0xff]
    }
}

/// The capture bar at 200 % on a dimmed made-up desktop of `size` pixels, the size of the
/// design's stills (which are drawn at 2x), with acrylic. `change` sets the bar's state.
fn bar_on_desktop(
    size: Size,
    dark: bool,
    quick_markup: bool,
    video_available: bool,
    change: impl Fn(&mut Bar),
) -> Bitmap {
    bar_on_desktop_with(size, dark, quick_markup, video_available, change, false)
}

/// [`bar_on_desktop`], with Alt's key tips shown under the bar when `key_tips`.
fn bar_on_desktop_with(
    size: Size,
    dark: bool,
    quick_markup: bool,
    video_available: bool,
    change: impl Fn(&mut Bar),
    key_tips: bool,
) -> Bitmap {
    let bounds = Rect {
        left: 0,
        top: 0,
        right: size.w as i32,
        bottom: size.h as i32,
    };
    let monitor = Monitor {
        id: MonitorId(1),
        bounds,
        scale_percent: 200,
        hdr: false,
    };
    let layout = Layout::new(vec![monitor.clone()]).unwrap();
    let selection = Selection::new(Mode::Rectangle, layout, Vec::new(), 8);
    let mut bar = capture_bar(
        &monitor,
        Mode::Rectangle,
        quick_markup,
        video_available,
        false,
        false,
    );
    change(&mut bar);
    let tips = bar_key_tips(&bar, bounds);
    let r = Renderer::new(Backend::Software).unwrap();
    let image = r.image(&desktop(size, dark)).unwrap();
    let mut t = r.offscreen(size).unwrap();
    let mut p = t.begin().unwrap();
    let view = OverlayView {
        selection: &selection,
        bar: &bar,
        strip: None,
        focus: None,
        monitor: bounds,
        dim: 0.6,
        size_label: None,
        dark,
        accent: design_accent(dark),
        motion: Motion::settled(),
        backdrop: &Backdrop::new(0.6),
        transparency: true,
        exiting: false,
        markup: MarkupView {
            key_tips: key_tips.then_some(&tips),
            ..MarkupView::default()
        },
    };
    paint_overlay(&mut p, &image, &view);
    p.finish().unwrap();
    t.read_back().unwrap()
}

/// Matches the design's still of the same name (`bar-stage1-*`, `bar-stage1-markup-on-*`,
/// `bar-full-*`, `bar-full-menu-*`).
#[test]
fn bar_design_pictures() {
    const BAR: Size = Size { w: 1040, h: 200 };
    let (menu, h) = if cfg!(feature = "scrolling") {
        ("bar-menu-scrolling", 560)
    } else {
        ("bar-menu", 480)
    };
    for (dark, theme) in [(true, "dark"), (false, "light")] {
        assert_picture(
            &format!("bar-stage1-{theme}"),
            &bar_on_desktop(BAR, dark, false, false, |_| {}),
        );
        assert_picture(
            &format!("bar-markup-on-{theme}"),
            &bar_on_desktop(BAR, dark, true, false, |_| {}),
        );
        assert_picture(
            &format!("bar-full-{theme}"),
            &bar_on_desktop(BAR, dark, false, true, |_| {}),
        );
        let open = |bar: &mut Bar| {
            let centre = |r: Rect| Point {
                x: (r.left + r.right) / 2,
                y: (r.top + r.bottom) / 2,
            };
            let dropdown = bar.controls[0].rect;
            assert_eq!(bar.controls[0].id, ControlId::ModeMenu);
            bar.click(centre(dropdown));
            let window = bar.menu.items[1].rect;
            bar.hover(Some(centre(window)));
            assert_eq!(bar.menu.highlight, Some(ControlId::ModeWindow));
        };
        assert_picture(
            &format!("{menu}-{theme}"),
            &bar_on_desktop(Size { w: 1040, h }, dark, false, true, open),
        );
    }
}

/// Alt's key tips: one under each of the capture bar's controls
/// with an access key, centred under it 6 DIPs below its buttons (where a tooltip stands),
/// in the tooltip's look. The switch has one, under both its sides, for the side not
/// selected. The Record side has none for Quick markup and More tools, which it lacks.
#[test]
fn key_tips_stand_under_their_controls() {
    let bounds = Rect {
        left: 0,
        top: 0,
        right: 1040,
        bottom: 240,
    };
    let monitor = Monitor {
        id: MonitorId(1),
        bounds,
        scale_percent: 200,
        hdr: false,
    };
    let centre = |r: Rect| (r.left + r.right) / 2;
    let bar = capture_bar(&monitor, Mode::Rectangle, false, true, false, false);
    let tips = bar_key_tips(&bar, bounds);
    let keys: Vec<_> = tips.tips.iter().map(|t| (t.keys, t.id)).collect();
    assert_eq!(
        keys,
        [
            ("A", ControlId::ModeMenu),
            ("S", ControlId::Video),
            ("Q", ControlId::QuickMarkup),
            ("M", ControlId::MoreTools),
            ("X", ControlId::Close),
        ]
    );
    let rect_of = |id| bar.controls.iter().find(|c| c.id == id).unwrap().rect;
    for t in &tips.tips {
        let under = match t.id {
            ControlId::Video => rect_of(ControlId::Photo).union(&rect_of(ControlId::Video)),
            id => rect_of(id),
        };
        assert!((centre(t.rect) - centre(under)).abs() <= 1, "{}", t.keys);
        // The buttons end 8 px (4 DIPs) above the bar's edge; the tip stands 12 px below.
        assert_eq!(t.rect.top, bar.rect.bottom - 8 + 12, "{}", t.keys);
        assert_eq!((t.rect.width(), t.rect.height()), (40, 40), "{}", t.keys);
    }
    let video = capture_bar(&monitor, Mode::Rectangle, false, true, true, false);
    let tips = bar_key_tips(&video, bounds);
    let keys: Vec<_> = tips.tips.iter().map(|t| (t.keys, t.id)).collect();
    assert_eq!(
        keys,
        [
            ("A", ControlId::ModeMenu),
            ("S", ControlId::Photo),
            ("X", ControlId::Close),
        ]
    );
    const SIZE: Size = Size { w: 1040, h: 240 };
    for (dark, theme) in [(true, "dark"), (false, "light")] {
        let with = bar_on_desktop_with(SIZE, dark, false, true, |_| {}, true);
        assert!(with != bar_on_desktop_with(SIZE, dark, false, true, |_| {}, false));
        assert_picture(&format!("bar-key-tips-{theme}"), &with);
    }
}

/// Where the selection's undimmed hole reaches under the bar, the bar's backdrop is not
/// dimmed either. In light mode, where more of the backdrop shows through.
#[test]
fn bar_over_the_selection_picture() {
    let (monitor, layout, bar) = scene(0, 0, 100, Mode::Rectangle);
    let mut selection = Selection::new(Mode::Rectangle, layout, Vec::new(), 8);
    selection.on_pointer(Pointer::Down(Point { x: 0, y: 0 }));
    selection.on_pointer(Pointer::Move(Point { x: 400, y: 300 }));
    selection.on_pointer(Pointer::Up(Point { x: 400, y: 300 }));
    assert!(
        bar.rect.left < 400 && bar.rect.right > 400,
        "{:?}",
        bar.rect
    );
    let r = Renderer::new(Backend::Software).unwrap();
    let image = r.image(&pattern()).unwrap();
    let backdrop = Backdrop::new(0.6);
    let view = view(&selection, &bar, &monitor, &backdrop, None);
    let picture = paint_offscreen(&r, MONITOR.size(), |p| paint_overlay(p, &image, &view));
    assert_picture(
        "bar-over-selection",
        &picture.crop(rect(200, 0, 600, 100)).unwrap(),
    );
}

/// A press outside a selection held back: the outline's neutral pulse at its peak and the hint, in
/// WinUI's ToolTip look, beside the pointer 54 px right of the selection. Cropped round them.
fn misclick_picture(dark: bool) -> Bitmap {
    let monitor = Monitor {
        id: MonitorId(1),
        bounds: MONITOR,
        scale_percent: 100,
        hdr: false,
    };
    let layout = Layout::new(vec![monitor.clone()]).unwrap();
    let mut selection = Selection::new(Mode::Rectangle, layout, Vec::new(), 8);
    selection.on_pointer(Pointer::Down(Point { x: 100, y: 100 }));
    selection.on_pointer(Pointer::Move(Point { x: 400, y: 300 }));
    selection.on_pointer(Pointer::Up(Point { x: 400, y: 300 }));
    let bar = capture_bar(&monitor, Mode::Rectangle, true, false, false, false);
    let r = Renderer::new(Backend::Software).unwrap();
    let image = r.image(&pattern()).unwrap();
    let width = hint_text_width(&r, START_OVER_HINT, 100).unwrap();
    assert!(width > 100.0 && width < 160.0, "{width}");
    let hint = hint_beside(
        START_OVER_HINT,
        width,
        Point { x: 454, y: 210 },
        MONITOR,
        100,
    );
    let motion = Motion {
        border_flash: Some(1.0),
        ..Motion::SETTLED
    };
    let view = OverlayView {
        selection: &selection,
        bar: &bar,
        strip: None,
        focus: None,
        monitor: MONITOR,
        dim: 0.5,
        size_label: None,
        dark,
        accent: design_accent(dark),
        motion: &motion,
        backdrop: &Backdrop::new(0.5),
        transparency: true,
        exiting: false,
        markup: MarkupView {
            hint: Some(&hint),
            ..MarkupView::default()
        },
    };
    let picture = paint(&r, MONITOR, |p| paint_overlay(p, &image, &view));
    picture
        .crop(Rect {
            left: 40,
            top: 40,
            right: 640,
            bottom: 360,
        })
        .unwrap()
}

#[test]
fn start_over_hint_pictures() {
    assert_picture("hint-start-over-dark", &misclick_picture(true));
    assert_picture("hint-start-over-light", &misclick_picture(false));
}

/// What the desktop compositor shows of `over` (premultiplied) at `opacity` on `under`:
/// source-over, rounded to 8 bits.
fn compose(under: &Bitmap, over: &Bitmap, opacity: f32) -> Bitmap {
    if opacity == 0.0 {
        return under.clone();
    }
    let opaque = opacity == 1.0;
    let mut out = Bitmap::new(under.size);
    for ((o, &u), &v) in out
        .bgra
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(under.bgra.as_chunks::<4>().0)
        .zip(over.bgra.as_chunks::<4>().0)
    {
        if v[3] == 0 {
            *o = u;
            continue;
        }
        if opaque && v[3] == 255 {
            *o = v;
            continue;
        }
        let keep = 1.0 - opacity * f32::from(v[3]) / 255.0;
        for c in 0..4 {
            let value = opacity * f32::from(v[c]) + keep * f32::from(u[c]);
            o[c] = value.round().clamp(0.0, 255.0) as u8;
        }
    }
    out
}

/// The largest difference of one channel between two pictures of the same size, on the
/// pixels `on` picks and on the others.
fn differences(a: &Bitmap, b: &Bitmap, on: impl Fn(i32, i32) -> bool) -> (u8, u8) {
    let w = a.size.w as usize;
    let mut worst = (0, 0);
    for (i, (&p, &q)) in a
        .bgra
        .as_chunks::<4>()
        .0
        .iter()
        .zip(b.bgra.as_chunks::<4>().0)
        .enumerate()
    {
        if p == q {
            continue;
        }
        let d = p[0]
            .abs_diff(q[0])
            .max(p[1].abs_diff(q[1]))
            .max(p[2].abs_diff(q[2]))
            .max(p[3].abs_diff(q[3]));
        let (x, y) = ((i % w) as i32, (i / w) as i32);
        if on(x, y) {
            worst.0 = worst.0.max(d);
        } else {
            worst.1 = worst.1.max(d);
        }
    }
    worst
}

/// Composites a slice of [`LinePiece`]s from `src` (premultiplied BGRA) onto `dst` with
/// source-over blending and nearest-neighbor integer scaling, matching DirectComposition.
fn blit_pieces(dst: &mut Bitmap, src: &Bitmap, pieces: &[LinePiece]) {
    let (w, h) = (dst.size.w as i32, dst.size.h as i32);
    for piece in pieces {
        let shown = piece.shown();
        for y in shown.top.max(0)..shown.bottom.min(h) {
            let sy = (y - piece.offset.1).div_euclid(piece.scale.1);
            for x in shown.left.max(0)..shown.right.min(w) {
                let sx = (x - piece.offset.0).div_euclid(piece.scale.0);
                let Some(s) = src.pixel(sx as u32, sy as u32) else {
                    continue;
                };
                if s[3] == 0 {
                    continue;
                }
                let at = ((y as u32 * dst.size.w + x as u32) * 4) as usize;
                let keep = 1.0 - f32::from(s[3]) / 255.0;
                for c in 0..4 {
                    let v = f32::from(s[c]) + keep * f32::from(dst.bgra[at + c]);
                    dst.bgra[at + c] = v.round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    }
}

/// Renders the compositor's [`snip_render::SelectionLine`] layer for `view` (monitor-local
/// premultiplied BGRA) from its templates and pieces, matching `SelectionLine::paint` and
/// `SelectionLine::place`.
fn selection_line_layer(r: &Renderer, view: &OverlayView<'_>) -> Option<Bitmap> {
    let sel = selection_line_of(
        view.selection,
        view.motion,
        view.markup.extractor.as_ref(),
        view.markup.snap_guides,
        view.accent,
        view.exiting,
    )?;
    let m = view.monitor;
    let size = m.size();
    let local = sel.rect.translate(-m.left, -m.top);
    let scale = view.bar.scale_percent;
    let mut layer = Bitmap::new(size);

    let base_tpl = selection_base_template_for(scale, sel.thin, local.size());
    let side = base_tpl.size as u32;
    let mut base_target = r.offscreen(Size { w: side, h: side }).unwrap();
    let mut p = base_target.begin().unwrap();
    p.clear([0, 0, 0, 0]);
    paint_selection_base(
        &mut p,
        base_tpl.window,
        scale,
        view.dim,
        view.dark,
        sel.thin,
        sel.shadow,
        sel.outline_opacity,
    );
    p.finish().unwrap();
    let base_bmp = base_target.read_back().unwrap();
    blit_pieces(&mut layer, &base_bmp, &line_pieces(&base_tpl, local));

    let handles = (sel.handles && sel.handle_opacity > 0.0).then(|| {
        let tpl = handles_template_for(scale, sel.thin, sel.handle_grow, local.size());
        let mut t = r.offscreen(tpl.size).unwrap();
        let mut p = t.begin().unwrap();
        p.clear([0, 0, 0, 0]);
        paint_selection_handles(&mut p, &tpl, sel.handle_opacity);
        p.finish().unwrap();
        let bmp = t.read_back().unwrap();
        let pieces = selection_handle_pieces(&tpl, local);
        (bmp, pieces)
    });
    if let Some((bmp, pieces)) = &handles {
        blit_pieces(&mut layer, bmp, &pieces.halo);
    }

    let spec = selection_dash_spec(scale, sel.thin, sel.gap, sel.step, sel.outline_opacity);
    let horiz = paint_dash_strip(true, &spec, size.w + spec.period);
    let vert = paint_dash_strip(false, &spec, size.h + spec.period);
    let dp = selection_dash_pieces(&spec, local, size);
    blit_pieces(&mut layer, &horiz, &[dp[0]]);
    blit_pieces(&mut layer, &vert, &[dp[1]]);
    blit_pieces(&mut layer, &horiz, &[dp[2]]);
    blit_pieces(&mut layer, &vert, &[dp[3]]);

    let snap = selection_snap_template(scale, &sel).map(|tpl| {
        let mut t = r.offscreen(tpl.size).unwrap();
        let mut p = t.begin().unwrap();
        p.clear([0, 0, 0, 0]);
        paint_selection_snap(&mut p, &tpl);
        p.finish().unwrap();
        let bmp = t.read_back().unwrap();
        let pieces = selection_snap_pieces(&tpl, local);
        (bmp, pieces)
    });
    if let Some((bmp, pieces)) = &snap {
        blit_pieces(&mut layer, bmp, &pieces.edges);
    }

    if let Some((bmp, pieces)) = &handles {
        blit_pieces(&mut layer, bmp, &pieces.white);
    }
    if let Some((bmp, pieces)) = &snap {
        blit_pieces(&mut layer, bmp, &[pieces.bracket]);
    }
    Some(layer)
}

/// Paint the fixed layers once. A compositor fade changes only the opacity of the dim.
fn layers(r: &Renderer, image: &Image, view: &OverlayView<'_>) -> impl Fn(f32) -> Bitmap {
    let m = view.monitor;
    let picture = paint(r, m, |p| paint_picture(p, image, m));
    let underlay = paint(r, m, |p| paint_underlay(p, image, view));
    let marks = paint(r, m, |p| paint_marks(p, image, view));
    let full_center = dim_for_theme(view.dark);
    let edge = if view.dim <= 0.0 {
        0.0
    } else if view.dim < full_center {
        dim_edge(full_center) * (view.dim / full_center)
    } else {
        dim_edge(view.dim)
    };
    let mut dim = Bitmap::new(m.size());
    let (w, h) = (m.size().w as f32, m.size().h as f32);
    // The light's cover, at its opacity, as the compositor lays it in the bands' hole.
    let cover = view.motion.marks.light_fade.and_then(|f| {
        let r = f.rect.intersect(&m)?;
        Some((r, f.opacity))
    });
    let bands = dim_bands(view.selection, &view.motion.marks, m)
        .into_iter()
        .flatten();
    for (band, k) in bands.map(|b| (b, 1.0)).chain(cover) {
        for y in band.top..band.bottom {
            let v = ((y - m.top) as f32 + 0.5) / h;
            for x in band.left..band.right {
                let u = ((x - m.left) as f32 + 0.5) / w;
                let at = (((y - m.top) as u32 * m.size().w + (x - m.left) as u32) * 4) as usize;
                // Bands never overlap: each pixel is written once at most.
                assert_eq!(dim.bgra[at + 3], 0, "bands overlap at ({x}, {y})");
                let a = (vignette_alpha(u, v, view.dim, edge) * k * 255.0)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                let af = f32::from(a) / 255.0;
                let rr = ((f32::from(DIM_RGB[0]) * af).round() as u8).min(a);
                let gg = ((f32::from(DIM_RGB[1]) * af).round() as u8).min(a);
                let bb = ((f32::from(DIM_RGB[2]) * af).round() as u8).min(a);
                dim.bgra[at..at + 4].copy_from_slice(&[bb, gg, rr, a]);
            }
        }
    }
    let with_underlay = compose(&picture, &underlay, 1.0);
    let selection = selection_line_layer(r, view);
    move |opacity| {
        let with_dim = compose(&with_underlay, &dim, opacity);
        let with_sel = match &selection {
            Some(sel) => compose(&with_dim, sel, 1.0),
            None => with_dim,
        };
        compose(&with_sel, &marks, 1.0)
    }
}

/// The light coming in and going (`SelectionMotion::light_fade`): the compositor's cover
/// lies in the bands' hole and the layers compose into the whole picture mid-fade, and the
/// marks draw nothing more for it (the line that goes only fades where it was).
#[test]
fn the_light_s_cover_composes_into_the_overlay_and_leaves_the_marks_alone() {
    use snip_render::{SelectionAnimations, SelectionMotion};
    use std::time::{Duration, Instant};
    let r = Renderer::new(Backend::Software).unwrap();
    let image = r.image(&pattern()).unwrap();
    let backdrop = Backdrop::new(0.6);
    let (monitor, layout, bar) = scene(0, 0, 100, Mode::Window);
    let mut over = Selection::new(Mode::Window, layout.clone(), pattern_windows(), 8);
    over.on_pointer(Pointer::Move(Point { x: 600, y: 200 }));
    let none = Selection::new(Mode::Window, layout, Vec::new(), 8);
    let mut marks = SelectionAnimations::new(true);
    let start = Instant::now();
    marks.update(&over, 100, start);
    let coming = marks.motion(start + Duration::from_millis(40));
    let gone = start + Duration::from_secs(1);
    marks.update(&none, 100, gone);
    let going = marks.motion(gone + Duration::from_millis(40));
    for (selection, m) in [(&over, coming), (&none, going)] {
        let f = m.light_fade.expect("mid-fade");
        assert!(f.opacity > 0.2 && f.opacity < 0.8, "{f:?}");
        let with = Motion {
            marks: m,
            ..Motion::SETTLED
        };
        let without = Motion {
            marks: SelectionMotion {
                light_fade: None,
                ..m
            },
            ..Motion::SETTLED
        };
        let mut v = view(selection, &bar, &monitor, &backdrop, None);
        v.motion = &with;
        let d = layered_difference(&r, &image, &v);
        assert!(d <= 2, "{f:?}: off by {d}");
        let marks_with = paint(&r, monitor.bounds, |p| paint_marks(p, &image, &v));
        v.motion = &without;
        let marks_without = paint(&r, monitor.bounds, |p| paint_marks(p, &image, &v));
        assert!(marks_with == marks_without, "{f:?}");
    }
}

/// A monitor of the pattern's size at `bounds`'s top-left, its layout, and its capture bar
/// in `mode`.
fn scene(left: i32, top: i32, scale_percent: u32, mode: Mode) -> (Monitor, Layout, Bar) {
    let monitor = Monitor {
        id: MonitorId(1),
        bounds: Rect {
            left,
            top,
            right: left + 800,
            bottom: top + 600,
        },
        scale_percent,
        hdr: false,
    };
    let layout = Layout::new(vec![monitor.clone()]).unwrap();
    let bar = capture_bar(&monitor, mode, false, false, false, false);
    (monitor, layout, bar)
}

fn view<'a>(
    selection: &'a Selection,
    bar: &'a Bar,
    monitor: &Monitor,
    backdrop: &'a Backdrop,
    size_label: Option<String>,
) -> OverlayView<'a> {
    OverlayView {
        selection,
        bar,
        strip: None,
        focus: None,
        monitor: monitor.bounds,
        dim: 0.6,
        size_label,
        dark: false,
        accent: design_accent(false),
        motion: Motion::settled(),
        backdrop,
        transparency: true,
        exiting: false,
        markup: MarkupView::default(),
    }
}

/// The largest difference of a channel between `view` painted as one picture and its
/// layers composed.
fn layered_difference(r: &Renderer, image: &Image, view: &OverlayView<'_>) -> u8 {
    let whole = paint(r, view.monitor, |p| paint_overlay(p, image, view));
    compare_layers(r, image, view, &whole)
}

fn compare_layers(r: &Renderer, image: &Image, view: &OverlayView<'_>, whole: &Bitmap) -> u8 {
    let composed = layers(r, image, view);
    differences(whole, &composed(1.0), |_, _| true).0
}

#[test]
fn the_layers_compose_into_the_overlay() {
    let r = Renderer::new(Backend::Software).unwrap();
    let image = r.image(&pattern()).unwrap();
    let backdrop = Backdrop::new(0.6);
    let at = |x, y| Point { x, y };

    // Window mode on a monitor left of and above the primary: a window over its top-left
    // corner and past its edges, highlighted under the bar, then one inside it.
    let (monitor, layout, bar) = scene(-800, -600, 100, Mode::Window);
    let windows = vec![
        WindowInfo {
            id: 1,
            bounds: Rect {
                left: -808,
                top: -608,
                right: -300,
                bottom: -200,
            },
            title: String::new(),
        },
        WindowInfo {
            id: 2,
            bounds: Rect {
                left: -500,
                top: -100,
                right: -100,
                bottom: -20,
            },
            title: String::new(),
        },
    ];
    let mut selection = Selection::new(Mode::Window, layout, windows, 8);
    for p in [at(-700, -500), at(-200, -50)] {
        selection.on_pointer(Pointer::Move(p));
        assert!(selection.hover_window().is_some());
        let d = layered_difference(
            &r,
            &image,
            &view(&selection, &bar, &monitor, &backdrop, None),
        );
        assert!(d <= 2, "window under {p:?}: off by {d}");
    }

    // Nothing selected: one band dims the whole monitor.
    let (monitor, layout, bar) = scene(0, 0, 100, Mode::Rectangle);
    let selection = Selection::new(Mode::Rectangle, layout.clone(), Vec::new(), 8);
    let v = view(&selection, &bar, &monitor, &backdrop, None);
    assert_eq!(
        dim_bands(
            &selection,
            &snip_render::SelectionMotion::SETTLED,
            monitor.bounds
        )
        .map(|b| b[0]),
        Some(monitor.bounds)
    );
    assert!(layered_difference(&r, &image, &v) <= 2);

    // A selection reaching past the monitor's edges, under the bar, with its label inside.
    let mut selection = Selection::new(Mode::Rectangle, layout.clone(), Vec::new(), 8);
    selection.on_pointer(Pointer::Down(at(-50, -40)));
    selection.on_pointer(Pointer::Move(at(500, 300)));
    let label = selection
        .dragging_rect()
        .map(|r| snip_render::size_text(r.size()));
    let v = view(&selection, &bar, &monitor, &backdrop, label);
    let d = layered_difference(&r, &image, &v);
    assert!(d <= 2, "past the edges: off by {d}");

    // A freeform shape being drawn (no hole: the compositor dims everything), then selected:
    // its hole is no rectangle, so the marks layer paints its dim.
    let (monitor, layout, bar) = scene(0, 0, 100, Mode::Freeform);
    let mut selection = Selection::new(Mode::Freeform, layout, Vec::new(), 8);
    let points = [
        at(200, 150),
        at(500, 120),
        at(600, 400),
        at(300, 450),
        at(180, 300),
    ];
    selection.on_pointer(Pointer::Down(points[0]));
    for p in &points[1..] {
        selection.on_pointer(Pointer::Move(*p));
    }
    assert!(
        dim_bands(
            &selection,
            &snip_render::SelectionMotion::SETTLED,
            monitor.bounds
        )
        .is_some()
    );
    let d = layered_difference(
        &r,
        &image,
        &view(&selection, &bar, &monitor, &backdrop, None),
    );
    assert!(d <= 2, "drawing: off by {d}");
    selection.on_pointer(Pointer::Up(at(180, 300)));
    assert!(matches!(selection.region(), Some(Region::Path(_))));
    assert_eq!(
        dim_bands(
            &selection,
            &snip_render::SelectionMotion::SETTLED,
            monitor.bounds
        ),
        None
    );
    let d = layered_difference(
        &r,
        &image,
        &view(&selection, &bar, &monitor, &backdrop, None),
    );
    assert!(d <= 2, "selected: off by {d}");
}

/// Finding 2: Quick markup drawings and Scan text highlights must sit BELOW the selection
/// frame (dashed outline, corner brackets and side handles), while bars, the size label and
/// the lens sit ABOVE it.
#[test]
fn quick_markup_and_text_highlights_sit_under_the_selection_frame() {
    use snip_draw::{Color, Document, Object, Stroke};
    use snip_geometry::PointF;
    use snip_render::{DrawingView, TextView, WordLines};
    use snip_text::{Line, Recognised, Word, WordIndex};
    use std::sync::Arc;

    with_selected(true, 150, 0.6, false, |r, image, base_view| {
        // Thick opaque red stroke crossing across the top-left corner bracket, top dashed
        // edge, top side pill, and left edge of the selection (100, 100, 401, 301).
        let mut doc = Document::new(MONITOR.size());
        doc.add(Object::Stroke(Stroke {
            points: vec![PointF { x: 80.0, y: 102.0 }, PointF { x: 420.0, y: 102.0 }].into(),
            color: Color {
                r: 230,
                g: 20,
                b: 20,
                a: 255,
            },
            width: 24.0,
            highlighter: false,
        }));
        doc.add(Object::Stroke(Stroke {
            points: vec![PointF { x: 102.0, y: 80.0 }, PointF { x: 102.0, y: 320.0 }].into(),
            color: Color {
                r: 20,
                g: 180,
                b: 40,
                a: 255,
            },
            width: 20.0,
            highlighter: false,
        }));
        // Scan text word whose highlight box reaches the top-left and bottom edges.
        let words = Arc::new(Recognised {
            lines: vec![Line {
                words: vec![Word {
                    text: "Edge".into(),
                    height: None,
                    rect: Rect {
                        left: 0,
                        top: 0,
                        right: 120,
                        bottom: 40,
                    }
                    .into(),
                }],
            }],
        });
        let lines = Arc::new(WordLines::of(&words));
        let idx = WordIndex { line: 0, word: 0 };
        let v = OverlayView {
            markup: MarkupView {
                drawing: Some(DrawingView {
                    caption_frame: None,
                    doc: &doc,
                    in_progress: None,
                    hidden: None,
                    selected: None,
                    handle_scale: 1.0,
                    revision: 1,
                    dirty: None,
                }),
                text: Some(TextView {
                    words: &words,
                    lines: &lines,
                    selected: Some((idx, idx)),
                    hovered: None,
                    origin: Point { x: 100, y: 100 },
                    revision: 1,
                }),
                ..MarkupView::default()
            },
            ..OverlayView {
                size_label: base_view.size_label.clone(),
                ..*base_view
            }
        };
        let d = layered_difference(r, image, &v);
        assert!(
            d <= 2,
            "drawing and text highlights over selection edge differed from paint_overlay by {d}"
        );
        // `paint_marks` must carry ZERO drawing or Scan text pixels so it can never cover
        // `SelectionLine`, while keeping size label, bars, and lens above `SelectionLine`.
        let marks_with = paint(r, v.monitor, |p| paint_marks(p, image, &v));
        let marks_base = paint(r, base_view.monitor, |p| paint_marks(p, image, base_view));
        assert!(
            marks_with == marks_base,
            "Quick markup drawing and Scan text highlights must not paint on marks"
        );
        // Also verify with a lens overlapping the selection corner: lens sits on `marks`
        // strictly above `SelectionLine`, while drawing/text stay strictly below it.
        let lens_view = snip_render::LensView {
            lens: snip_render::lens(
                Point { x: 100, y: 100 },
                Point { x: 100, y: 100 },
                v.monitor,
                150,
                snip_render::LensZoom::X6.cell_px(150),
            ),
            selection: Some(Rect {
                left: 100,
                top: 100,
                right: 401,
                bottom: 301,
            }),
            dim: v.dim,
            opacity: 1.0,
        };
        let v_lens = OverlayView {
            markup: MarkupView {
                lens: Some(lens_view),
                ..v.markup
            },
            ..OverlayView {
                size_label: v.size_label.clone(),
                ..v
            }
        };
        let d_lens = layered_difference(r, image, &v_lens);
        assert!(
            d_lens <= 2,
            "lens + size label + bar above SelectionLine with drawing/text below differed by {d_lens}"
        );
    });
}

/// Round 3 Finding 4: while `selection_on_marks` fallback is active during a recording hand-off
/// exit fade, `paint_marks` must paint the retracting/fading selection frame matching
/// `paint_overlay`, and `changed_parts` must dirty the frame ring as the fade progresses.
#[test]
fn exiting_fallback_marks_paints_recording_fade_matching_paint_overlay() {
    use snip_render::{Changed, changed_parts, footprint};

    with_selected(true, 125, 0.6, true, |r, image, base_view| {
        let mut prev_fp = None;
        for fade in [1.0_f32, 0.55, 0.0] {
            let mut motion = Motion::SETTLED;
            motion.exiting_marks_fade = Some(fade);
            let mut v = OverlayView {
                motion: &motion,
                markup: MarkupView {
                    selection_on_marks: true,
                    ..base_view.markup
                },
                size_label: base_view.size_label.clone(),
                ..*base_view
            };
            let expected = paint(r, v.monitor, |p| paint_overlay(p, image, &v));
            let pic = paint(r, v.monitor, |p| paint_picture(p, image, v.monitor));
            let marks = paint(r, v.monitor, |p| paint_marks(p, image, &v));
            let shown = compose(&pic, &marks, 1.0);
            let (off, _) = differences(&shown, &expected, |_, _| true);
            assert!(
                off <= 2,
                "fallback exit marks at fade {fade} differed from paint_overlay by {off}/255"
            );
            let fp = footprint(&v);
            if let Some(before) = prev_fp.as_ref() {
                let changed = changed_parts(Some(before), &fp);
                assert!(
                    !matches!(&changed, Changed::Parts(p) if p.is_empty()),
                    "changed_parts must dirty the selection ring when exiting_marks_fade changes to {fade}"
                );
            }
            prev_fp = Some(fp);
            v.markup.selection_on_marks = false;
        }
    });
}

#[test]
fn the_compositor_fade_of_the_exit_shows_what_one_surface_painted_at_that_dim() {
    // Closing, the marks layer holds nothing but a freeform shape's dim: the compositor's
    // fade of the vignette bands to opacity k shows the frame painted at dim_for_theme·k.
    for dark in [true, false] {
        let full = dim_for_theme(dark);
        with_selected(dark, 100, full, true, |r, image, view| {
            let composed = layers(r, image, view);
            let mut target = r.offscreen(view.monitor.size()).unwrap();
            for k in [0.0, 0.25, 0.5, 1.0] {
                let shown = composed(k);
                let exit = OverlayView {
                    dim: full * k,
                    exiting: true,
                    backdrop: &Backdrop::new(0.6),
                    size_label: view.size_label.clone(),
                    ..*view
                };
                let painted = paint_into(&mut target, view.monitor, |p| {
                    paint_overlay(p, image, &exit)
                });
                let (off, _) = differences(&shown, &painted, |_, _| true);
                assert!(off <= 2, "dark {dark}, k {k}: off by {off}");
            }
        });
    }
}

/// The outer cutout lift shadow paints strictly outside the selection (darkening pixels
/// just beyond its edge relative to the vignette alone) and never touches pixels inside it.
#[test]
fn cutout_lift_shadow_paints_outside_selection_and_leaves_inside_untouched() {
    let original = pattern();
    let full = dim_for_theme(true);
    let (active, dim_only, sel_layer, marks) =
        with_selected(true, 100, full, false, |r, image, view| {
            (
                paint(r, view.monitor, |p| paint_overlay(p, image, view)),
                painted_exit(r, image, view, full),
                selection_line_layer(r, view).unwrap(),
                paint(r, view.monitor, |p| paint_marks(p, image, view)),
            )
        });
    let luma = |px: [u8; 4]| u32::from(px[0]) + u32::from(px[1]) + u32::from(px[2]);

    // Selection is 100..401 x 100..301; sample well inside (clear of outline/handles):
    // pixels must be bit-identical to the frozen pattern.
    for (x, y) in [(120, 120), (250, 200), (380, 280), (110, 250)] {
        assert_eq!(
            active.pixel(x, y),
            original.pixel(x, y),
            "inside ({x}, {y}) was modified"
        );
    }

    // Sample 4 px outside each edge (past the 1 px halo, well inside the 14 DIP shadow):
    // active must be strictly darker than the vignette-only exit frame, while far outside
    // (30 px away, past 14 DIP) matches the vignette-only exit frame.
    for (x, y) in [(96, 200), (405, 200), (250, 96), (250, 305)] {
        let with_shadow = luma(active.pixel(x, y).unwrap());
        let without_shadow = luma(dim_only.pixel(x, y).unwrap());
        assert!(
            with_shadow < without_shadow,
            "expected cutout shadow at ({x}, {y}): active {with_shadow} >= dim_only {without_shadow}"
        );
    }
    // 30 px left of the selection (clear of bar, strip, label, and 14 px shadow).
    assert_eq!(active.pixel(70, 200), dim_only.pixel(70, 200));

    // Verify the compositor's selection line owns the cutout shadow (non-zero alpha outside,
    // zero alpha inside and far outside), while the marks layer has zero alpha there.
    assert!(sel_layer.pixel(96, 200).unwrap()[3] > 0);
    assert!(sel_layer.pixel(405, 200).unwrap()[3] > 0);
    assert_eq!(sel_layer.pixel(250, 200).unwrap()[3], 0);
    assert_eq!(sel_layer.pixel(70, 200).unwrap()[3], 0);
    assert_eq!(marks.pixel(96, 200).unwrap()[3], 0);
    assert_eq!(marks.pixel(405, 200).unwrap()[3], 0);
    assert_eq!(marks.pixel(250, 200).unwrap()[3], 0);
    assert_eq!(marks.pixel(70, 200).unwrap()[3], 0);
}

// The Text extractor's look (Snipping Tool's, measured 2026-11-27).

/// "Hello world" on one line and "Bye" under it, in the read picture's pixels.
fn extractor_words() -> snip_text::Recognised {
    let word = |text: &str, left: f32, top: f32, w: f32| snip_text::Word {
        text: text.into(),
        height: None,
        rect: snip_geometry::RectF {
            left,
            top,
            right: left + w,
            bottom: top + 18.0,
        },
    };
    snip_text::Recognised {
        lines: vec![
            snip_text::Line {
                words: vec![
                    word("Hello", 20.0, 30.0, 60.0),
                    word("world", 90.0, 30.0, 64.0),
                ],
            },
            snip_text::Line {
                words: vec![word("Bye", 20.0, 70.0, 40.0)],
            },
        ],
    }
}

/// The Text extractor's overlay at 150 % with a rectangle selected from 100,100 to
/// 400,300, showing `extractor`, its bar's look `dark`, handed to `f`.
fn with_extractor<T>(
    dark: bool,
    extractor: impl FnOnce(&Bar) -> snip_render::ExtractorView<'static>,
    f: impl FnOnce(&Renderer, &Image, &OverlayView<'_>) -> T,
) -> T {
    let monitor = Monitor {
        id: MonitorId(1),
        bounds: MONITOR,
        scale_percent: 150,
        hdr: false,
    };
    let layout = Layout::new(vec![monitor.clone()]).unwrap();
    let mut selection = Selection::new(Mode::Rectangle, layout, Vec::new(), 8);
    selection.on_pointer(Pointer::Down(Point { x: 100, y: 100 }));
    selection.on_pointer(Pointer::Move(Point { x: 400, y: 300 }));
    selection.on_pointer(Pointer::Up(Point { x: 400, y: 300 }));
    let bar = snip_render::extractor_bar(&monitor, true, true, false, false);
    let r = Renderer::new(Backend::Software).unwrap();
    let image = r.image(&pattern()).unwrap();
    let view = OverlayView {
        selection: &selection,
        bar: &bar,
        strip: None,
        focus: None,
        monitor: MONITOR,
        dim: 0.6,
        size_label: None,
        dark,
        accent: design_accent(dark),
        motion: Motion::settled(),
        backdrop: &Backdrop::new(0.6),
        transparency: true,
        exiting: false,
        markup: MarkupView {
            extractor: Some(extractor(&bar)),
            ..MarkupView::default()
        },
    };
    f(&r, &image, &view)
}

/// The glow 260 ms after the release: its colours turned 60 degrees clockwise, at its width
/// then; no outline or handles yet.
fn glow_now() -> snip_render::ExtractorGlow {
    snip_render::extractor_glow(std::time::Duration::from_millis(260), None, true).unwrap()
}

#[test]
fn the_extractor_glow_picture() {
    let glow = glow_now();
    assert!((glow.turn_deg - 60.06).abs() < 0.01, "{}", glow.turn_deg);
    let picture = with_extractor(
        false,
        |_| snip_render::ExtractorView {
            glow: Some(glow),
            ..snip_render::ExtractorView::default()
        },
        |r, image, view| paint(r, MONITOR, |p| paint_overlay(p, image, view)),
    );
    // The gradient's pink lies 60 degrees clockwise from 3 o'clock, below the centre's
    // right; its blue-violet opposite, above its left. Both just outside the edge.
    let centre = (250.5_f32, 200.5_f32);
    let on_edge = |deg: f32| {
        let (s, c) = deg.to_radians().sin_cos();
        // Out from the centre to just past the rectangle's edge.
        let k = (150.0 / c.abs().max(1e-6)).min(100.0 / s.abs().max(1e-6)) + 4.0;
        let (x, y) = (centre.0 + k * c, centre.1 + k * s);
        picture.pixel(x as u32, y as u32).unwrap()
    };
    let near = |a: [u8; 4], b: [u8; 4]| a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= 24);
    let pink = snip_render::glow_colour(60.0, &glow);
    assert!(near(on_edge(60.0), pink), "{:?} vs {pink:?}", on_edge(60.0));
    let blue = snip_render::glow_colour(240.0, &glow);
    assert!(
        near(on_edge(240.0), blue),
        "{:?} vs {blue:?}",
        on_edge(240.0)
    );
    assert_picture(
        "extractor-glow",
        &picture
            .crop(Rect {
                left: 80,
                top: 80,
                right: 420,
                bottom: 320,
            })
            .unwrap(),
    );
}

/// What the Text extractor's toast says when it found no text.
const NO_TEXT: &str = "There was no text detected";

/// The toast saying `message` beside `anchor` on [`MONITOR`] (or `area`) at 150 %, `t` ms
/// after it appeared, its text measured with `r`.
fn toast_at(
    r: &Renderer,
    anchor: snip_render::ToastAnchor,
    message: snip_render::ToastMessage<'static>,
    area: Rect,
    t: u64,
) -> Option<snip_render::BarToast<'static>> {
    let text = snip_render::measure_toast_text(r, message.text, 150).unwrap();
    let since = std::time::Duration::from_millis(t);
    snip_render::bar_toast(anchor, message, text, area, 150, since, None, true)
}

/// The extractor's toast saying no text was found, under its bar, `t` ms after it appeared.
fn extractor_toast(r: &Renderer, bar: &Bar, t: u64) -> Option<snip_render::BarToast<'static>> {
    let anchor = snip_render::ToastAnchor {
        bar: bar.rect,
        side: snip_render::ToastSide::Below,
    };
    let message = snip_render::ToastMessage {
        kind: snip_render::ToastKind::Note,
        text: NO_TEXT,
    };
    toast_at(r, anchor, message, MONITOR, t)
}

#[test]
fn the_extractor_no_text_toast_pictures() {
    for (dark, name) in [
        (false, "extractor-no-text-light"),
        (true, "extractor-no-text-dark"),
    ] {
        // At rest: 8 DIPs (12 pixels) under the bar, centred on it, 40 DIPs high.
        let (picture, area) = with_extractor(
            dark,
            |_| snip_render::ExtractorView::default(),
            |r, image, view| {
                let toast = extractor_toast(r, view.bar, 1000).unwrap();
                let bar = view.bar.rect;
                assert_eq!(toast.now(), toast.rest);
                assert_eq!(toast.rest.top, bar.bottom + 12);
                assert_eq!(toast.rest.height(), 60);
                assert!((toast.rest.left + toast.rest.right - bar.left - bar.right).abs() <= 1);
                let view = with_toast(view, Some(toast));
                (
                    paint(r, MONITOR, |p| paint_overlay(p, image, &view)),
                    toast_picture_area(bar, toast.rest),
                )
            },
        );
        assert_picture(name, &picture.crop(area).unwrap());
    }
}

/// The part of the monitor a toast's pictures show: its bar, the toast and some of its
/// shadow.
fn toast_picture_area(bar: Rect, toast: Rect) -> Rect {
    let both = bar.union(&toast);
    Rect {
        left: (both.left - 24).max(0),
        top: (both.top - 24).max(0),
        right: both.right + 24,
        bottom: (both.bottom + 24).min(MONITOR.bottom),
    }
}

/// `view` with the toast `toast`.
fn with_toast<'a>(
    view: &OverlayView<'a>,
    toast: Option<snip_render::BarToast<'a>>,
) -> OverlayView<'a> {
    OverlayView {
        selection: view.selection,
        bar: view.bar,
        strip: view.strip,
        focus: view.focus,
        monitor: view.monitor,
        dim: view.dim,
        size_label: view.size_label.clone(),
        dark: view.dark,
        accent: view.accent,
        motion: view.motion,
        backdrop: view.backdrop,
        transparency: view.transparency,
        exiting: view.exiting,
        markup: MarkupView {
            toast,
            ..view.markup
        },
    }
}

#[test]
fn the_toast_repaints_only_round_itself_and_ends_on_the_bar_as_it_is() {
    use snip_render::{Changed, changed_parts, footprint, paint_marks_parts};
    for dark in [false, true] {
        with_extractor(
            dark,
            |_| snip_render::ExtractorView::default(),
            |r, image, view| {
                let toast = |t: u64| extractor_toast(r, view.bar, t);
                // Unseen at its start, the bar is painted as it is without a toast.
                let none = with_toast(view, None);
                let plain = paint(r, MONITOR, |p| paint_overlay(p, image, &none));
                let start = with_toast(view, toast(0));
                assert!(paint(r, MONITOR, |p| paint_overlay(p, image, &start)) == plain);
                // Each frame of its entrance, hold and leave, painted over the one before
                // by the parts that changed, is that frame painted whole; the parts lie
                // round where it moves, its shadow included. The last frame, the toast
                // gone, is the bar as it is.
                let times = [0, 4, 30, 100, 167, 250, 1000, 3250, 3335, 3416, 3417];
                let around = toast(0).unwrap().area().union(&toast(1000).unwrap().area());
                let mut whole_t = r.offscreen(MONITOR.size()).unwrap();
                let mut marks = |v: &OverlayView<'_>| {
                    let mut p = whole_t.begin().unwrap();
                    paint_marks(&mut p, image, v);
                    p.finish().unwrap();
                    whole_t.read_back().unwrap()
                };
                let mut target = r.offscreen(MONITOR.size()).unwrap();
                let mut shown = with_toast(view, toast(times[0]));
                let mut p = target.begin().unwrap();
                paint_marks(&mut p, image, &shown);
                p.finish().unwrap();
                let mut last = toast(times[0]);
                for &t in &times[1..] {
                    let now = with_toast(view, toast(t));
                    let changed = changed_parts(Some(&footprint(&shown)), &footprint(&now));
                    if toast(t) == last {
                        // At rest, or not moved by a whole pixel: nothing changes.
                        assert!(matches!(&changed, Changed::Parts(p) if p.is_empty()));
                        continue;
                    }
                    last = toast(t);
                    let Changed::Parts(parts) = &changed else {
                        panic!("the whole frame at {t} ms");
                    };
                    assert!(!parts.is_empty(), "nothing at {t} ms");
                    for part in parts {
                        assert_eq!(part.intersect(&around), Some(*part), "at {t} ms");
                    }
                    let mut p = target.begin().unwrap();
                    paint_marks_parts(&mut p, image, &now, parts);
                    p.finish().unwrap();
                    let (partial, whole) = (target.read_back().unwrap(), marks(&now));
                    assert!(
                        partial.bgra == whole.bgra,
                        "pixels left over at {t} ms, dark {dark}"
                    );
                    shown = now;
                }
                assert!(toast(3417).is_none());
                assert!(marks(&shown) == marks(&none), "the bar as it is at the end");
            },
        );
    }
}

#[test]
fn the_toast_comes_out_from_under_its_bar_which_stays_whole() {
    with_extractor(
        true,
        |_| snip_render::ExtractorView::default(),
        |r, image, view| {
            let bar = view.bar.rect;
            let none = with_toast(view, None);
            let plain = paint(r, MONITOR, |p| paint_overlay(p, image, &none));
            // 4 ms in, it is still partly behind the bar: the bar's pixels (but for its
            // rounded corners) are the bar's alone, the toast shows under it, just
            // beginning to.
            let early = toast_at_view(r, view, 4);
            assert!(early.now().top < bar.bottom);
            let v = with_toast(view, Some(early));
            let picture = paint(r, MONITOR, |p| paint_overlay(p, image, &v));
            let corner = snip_geometry::dip_to_px(8.0, 150);
            let inside = Rect {
                left: bar.left + corner,
                top: bar.top + 1,
                right: bar.right - corner,
                bottom: bar.bottom - 1,
            };
            assert!(picture.crop(inside) == plain.crop(inside));
            assert!(picture != plain);
        },
    );
}

/// The extractor's toast of `view` `t` ms after it appeared.
fn toast_at_view(r: &Renderer, view: &OverlayView<'_>, t: u64) -> snip_render::BarToast<'static> {
    extractor_toast(r, view.bar, t).unwrap()
}

/// The Scan text scenes' monitor, wide enough for Quick markup's toolbar at 150 %, and the
/// selection they use: the toolbar fits under it.
const WIDE: Rect = Rect {
    left: 0,
    top: 0,
    right: 1400,
    bottom: 600,
};
const SCAN_FROM: Point = Point { x: 500, y: 60 };
const SCAN_TO: Point = Point { x: 1300, y: 260 };

/// [`pattern`] repeated across: a made-up desktop as wide as [`WIDE`].
fn wide_pattern() -> Bitmap {
    let one = pattern();
    let mut b = Bitmap::new(WIDE.size());
    let (w, wide) = (one.size.w as usize, WIDE.size().w as usize);
    for y in 0..WIDE.size().h as usize {
        for x in 0..wide {
            let from = (y * w + x % w) * 4;
            let to = (y * wide + x) * 4;
            b.bgra[to..to + 4].copy_from_slice(&one.bgra[from..from + 4]);
        }
    }
    b
}

/// The capture overlay at 150 % with a rectangle selected from `from` to `to` and Quick
/// markup's toolbar beside it, Scan text on, its look `dark`, handed to `f` with the
/// selection's rectangle.
fn with_toolbar<T>(
    dark: bool,
    from: Point,
    to: Point,
    f: impl FnOnce(&Renderer, &Image, &OverlayView<'_>, Rect) -> T,
) -> T {
    let monitor = Monitor {
        id: MonitorId(1),
        bounds: WIDE,
        scale_percent: 150,
        hdr: false,
    };
    let layout = Layout::new(vec![monitor.clone()]).unwrap();
    let mut selection = Selection::new(Mode::Rectangle, layout, Vec::new(), 8);
    selection.on_pointer(Pointer::Down(from));
    selection.on_pointer(Pointer::Move(to));
    selection.on_pointer(Pointer::Up(to));
    let bar = capture_bar(&monitor, Mode::Rectangle, true, false, false, false);
    let toolbar = snip_render::markup_toolbar(
        snip_render::ToolbarKind::Overlay,
        150,
        snip_draw::Tool::Select,
        &snip_draw::default_style(),
        false,
        false,
        snip_render::TextTools::On,
        snip_render::RecordAction::Hidden,
    );
    let sel = Rect {
        left: from.x,
        top: from.y,
        right: to.x + 1,
        bottom: to.y + 1,
    };
    let gap = snip_geometry::dip_to_px(snip_render::TOOLBAR_GAP_DIP, 150);
    let at = snip_render::place_toolbar(sel, toolbar.rect.size(), WIDE, gap);
    let strip = toolbar.translate(at.x, at.y);
    let r = Renderer::new(Backend::Software).unwrap();
    let image = r.image(&wide_pattern()).unwrap();
    let view = OverlayView {
        selection: &selection,
        bar: &bar,
        strip: Some(&strip),
        focus: None,
        monitor: WIDE,
        dim: 0.6,
        size_label: None,
        dark,
        accent: design_accent(dark),
        motion: Motion::settled(),
        backdrop: &Backdrop::new(0.6),
        transparency: true,
        exiting: false,
        markup: MarkupView::default(),
    };
    f(&r, &image, &view, sel)
}

/// Scan text's toast beside the toolbar `strip` next to `selection`, `t` ms after it
/// appeared: away from the selection, or the other way without room.
fn toolbar_toast(
    r: &Renderer,
    strip: &Bar,
    selection: Rect,
    t: u64,
) -> Option<snip_render::BarToast<'static>> {
    let message = snip_render::ToastMessage {
        kind: snip_render::ToastKind::Note,
        text: "There was no text or QR codes detected",
    };
    let text = snip_render::measure_toast_text(r, message.text, 150).unwrap();
    let side = snip_render::toast_side(strip.rect, Some(selection), WIDE, 150, text);
    let anchor = snip_render::ToastAnchor {
        bar: strip.rect,
        side,
    };
    toast_at(r, anchor, message, WIDE, t)
}

#[test]
fn scan_text_s_toast_sits_beyond_the_toolbar_away_from_the_selection() {
    for (dark, name) in [
        (false, "scan-text-no-text-light"),
        (true, "scan-text-no-text-dark"),
    ] {
        // The toolbar under the selection: the toast 8 DIPs under it, centred on it; the
        // toolbar and the capture bar stay as they are.
        let (picture, area) = with_toolbar(dark, SCAN_FROM, SCAN_TO, |r, image, view, sel| {
            let strip = view.strip.unwrap();
            assert!(strip.rect.top > sel.bottom);
            let toast = toolbar_toast(r, strip, sel, 1000).unwrap();
            assert_eq!(toast.anchor.side, snip_render::ToastSide::Below);
            assert_eq!(toast.rest.top, strip.rect.bottom + 12);
            let centre = toast.rest.left + toast.rest.right - strip.rect.left - strip.rect.right;
            assert!(centre.abs() <= 1);
            let with = with_toast(view, Some(toast));
            let picture = paint(r, WIDE, |p| paint_overlay(p, image, &with));
            let plain = paint(r, WIDE, |p| paint_overlay(p, image, view));
            let mid = ((toast.rest.left + toast.rest.right) / 2) as u32;
            let row_y = ((toast.rest.top + toast.rest.bottom) / 2) as u32;
            assert_ne!(picture.pixel(mid, row_y), plain.pixel(mid, row_y));
            for b in [view.bar.rect, strip.rect] {
                let (x, y) = (((b.left + b.right) / 2) as u32, (b.top + 4) as u32);
                assert_eq!(picture.pixel(x, y), plain.pixel(x, y));
            }
            (picture, toast_picture_area(strip.rect, toast.rest))
        });
        assert_picture(name, &picture.crop(area).unwrap());
    }
    // A selection near the monitor's bottom: the toolbar above it, the toast above the
    // toolbar, coming out upward.
    let from = Point { x: 500, y: 300 };
    let to = Point { x: 1300, y: 560 };
    with_toolbar(true, from, to, |r, _, view, sel| {
        let strip = view.strip.unwrap();
        assert!(strip.rect.bottom < sel.top);
        let toast = toolbar_toast(r, strip, sel, 1000).unwrap();
        assert_eq!(toast.anchor.side, snip_render::ToastSide::Above);
        assert_eq!(toast.rest.bottom, strip.rect.top - 12);
        assert!(toolbar_toast(r, strip, sel, 0).unwrap().offset > 0);
    });
}

/// The colour picker's overlay at 150 % on the made-up desktop, its bar showing #07C82C,
/// its look `dark`: the value's copy button showing the check when `copied`, `ms` into
/// the cross-fade from Copy's glyph (`None`: settled), handed to `f`.
fn with_picker_bar<T>(
    dark: bool,
    copied: bool,
    ms: Option<u64>,
    f: impl FnOnce(&Renderer, &Image, &OverlayView<'_>) -> T,
) -> T {
    let monitor = Monitor {
        id: MonitorId(1),
        bounds: MONITOR,
        scale_percent: 150,
        hdr: false,
    };
    let layout = Layout::new(vec![monitor.clone()]).unwrap();
    // The picker shows the screen undimmed, with no selection, its bar on top.
    let selection = Selection::new(Mode::Rectangle, layout, Vec::new(), 8);
    let colour = [0x2c, 0xc8, 0x07, 0xff];
    let plain =
        snip_render::color_picker_bar(&monitor, colour, snip_render::ColorFormat::Hex, true);
    let now = std::time::Instant::now();
    let mut bar = plain.clone();
    let mut check = snip_render::CopiedCheck::default();
    if copied {
        check.copied(ControlId::HexValue, now);
    }
    check.mark(&mut bar.controls, now);
    let motion = match ms {
        Some(ms) => {
            // The bar has shown a while: only the copy button moves.
            let mut a = snip_render::BarAnimations::new(true);
            a.update(&plain, None, now - std::time::Duration::from_secs(1));
            a.update(&bar, None, now);
            a.motion(now + std::time::Duration::from_millis(ms))
        }
        None => Motion::SETTLED,
    };
    let r = Renderer::new(Backend::Software).unwrap();
    let image = r.image(&pattern()).unwrap();
    let view = OverlayView {
        selection: &selection,
        bar: &bar,
        strip: None,
        focus: None,
        monitor: MONITOR,
        dim: 0.0,
        size_label: None,
        dark,
        accent: design_accent(dark),
        motion: &motion,
        backdrop: &Backdrop::new(0.6),
        transparency: true,
        exiting: false,
        markup: MarkupView::default(),
    };
    f(&r, &image, &view)
}

/// The picker's bar of [`with_picker_bar`] as painted on the overlay, cut to the bar and
/// its shadow, with the bar in the picture's pixels.
fn picker_bar_picture(dark: bool, copied: bool, ms: Option<u64>) -> (Bitmap, Bar) {
    with_picker_bar(dark, copied, ms, |r, image, view| {
        let area = toast_picture_area(view.bar.rect, view.bar.rect);
        let shown = paint(r, MONITOR, |p| paint_overlay(p, image, view));
        let bar = view.bar.translate(-area.left, -area.top);
        (shown.crop(area).unwrap(), bar)
    })
}

/// A copy from the picker's bar is confirmed in place,
/// the copy glyph beside the value swapped for the done toast's green check
/// (SystemFillColorSuccess); nothing else changes or moves.
#[test]
fn the_picker_bar_confirms_a_copy_with_a_check_on_its_copy_button() {
    for (dark, theme) in [(false, "light"), (true, "dark")] {
        let (plain, bar) = picker_bar_picture(dark, false, None);
        let (copied, copied_bar) = picker_bar_picture(dark, true, None);
        assert_eq!(bar.rect, copied_bar.rect, "the bar keeps its size");
        let glyph = crate::common::copy_glyph_box(&bar, ControlId::HexValue);
        assert!(
            crate::common::changed_only_in(&plain, &copied, glyph) > 20,
            "{theme}"
        );
        // It reads against the acrylic: 3:1 at least (WCAG's non-text contrast).
        let c = crate::common::glyph_contrast(&copied, glyph);
        assert!(c >= 3.0, "{theme}: contrast {c}");
        assert_picture(&format!("picker-bar-copied-{theme}"), &copied);
    }
}

/// The check comes in a cross-fade on the copy button only: Copy's glyph fades out over
/// 83 ms, then the check fades in over 167 ms.
#[test]
fn the_check_cross_fades_with_copy_s_glyph() {
    let (plain, _) = picker_bar_picture(false, false, None);
    let (copied, _) = picker_bar_picture(false, true, None);
    let (start, _) = picker_bar_picture(false, true, Some(0));
    let (gap, bar) = picker_bar_picture(false, true, Some(83));
    let (end, _) = picker_bar_picture(false, true, Some(250));
    assert!(start == plain, "starts from Copy's glyph");
    assert!(end == copied, "settles on the check");
    // Between the two, the copy button shows neither glyph for an instant.
    let glyph = crate::common::copy_glyph_box(&bar, ControlId::HexValue);
    assert!(crate::common::glyph_contrast(&gap, glyph) < 1.1);
}

/// Writes preview pictures of the picker's check to the folder `SNIP_PICKER_PREVIEWS`, at
/// 150 % on the made-up desktop: per theme, the bar with Copy's glyph, with the check, and
/// three frames of the cross-fade (40, 120 and 170 ms in). The editor's are written by
/// `editor_controls`' picker test. Run by hand with `--run-ignored only`.
#[test]
#[ignore = "writes preview pictures for a person to look at"]
fn picker_check_previews() {
    let Some(dir) = std::env::var_os("SNIP_PICKER_PREVIEWS").map(std::path::PathBuf::from) else {
        return;
    };
    std::fs::create_dir_all(&dir).unwrap();
    for (dark, theme) in [(false, "light"), (true, "dark")] {
        let write = |name: String, copied: bool, ms: Option<u64>| {
            let (shown, _) = picker_bar_picture(dark, copied, ms);
            snip_render::write_picture(&dir.join(name), &shown).unwrap();
        };
        write(format!("overlay-copy-{theme}.png"), false, None);
        write(format!("overlay-check-{theme}.png"), true, None);
        for (i, ms) in [40, 120, 170].into_iter().enumerate() {
            write(
                format!("overlay-fade-{}-{theme}.png", i + 1),
                true,
                Some(ms),
            );
        }
    }
}

/// Writes preview pictures to the folder `SNIP_TOAST_PREVIEWS` at 150 %, on the synthetic
/// desktop: per theme, the extractor's and Scan text's toasts at rest, and the extractor's
/// at 25, 75 and 250 ms into its entrance and 85 ms into its leave. Run by hand with
/// `--run-ignored only`.
#[test]
#[ignore = "writes preview pictures for a person to look at"]
fn toast_previews() {
    let Some(dir) = std::env::var_os("SNIP_TOAST_PREVIEWS").map(std::path::PathBuf::from) else {
        return;
    };
    std::fs::create_dir_all(&dir).unwrap();
    for (dark, theme) in [(false, "light"), (true, "dark")] {
        with_extractor(
            dark,
            |_| snip_render::ExtractorView::default(),
            |r, image, view| {
                let rest = extractor_toast(r, view.bar, 1000).unwrap();
                let area = toast_picture_area(view.bar.rect, rest.rest);
                let shot = |t: u64| {
                    let v = with_toast(view, extractor_toast(r, view.bar, t));
                    paint(r, MONITOR, |p| paint_overlay(p, image, &v))
                        .crop(area)
                        .unwrap()
                };
                let name = format!("extractor-no-text-{theme}.png");
                snip_render::write_picture(&dir.join(name), &shot(1000)).unwrap();
                for (i, t) in [25, 75, 250, 3250 + 85].into_iter().enumerate() {
                    let name = format!("motion-{}-{theme}.png", i + 1);
                    snip_render::write_picture(&dir.join(name), &shot(t)).unwrap();
                }
            },
        );
        let toolbar = with_toolbar(dark, SCAN_FROM, SCAN_TO, |r, image, view, sel| {
            let strip = view.strip.unwrap();
            let toast = toolbar_toast(r, strip, sel, 1000).unwrap();
            let v = with_toast(view, Some(toast));
            paint(r, WIDE, |p| paint_overlay(p, image, &v))
                .crop(toast_picture_area(strip.rect, toast.rest))
                .unwrap()
        });
        let name = format!("overlay-scan-text-{theme}.png");
        snip_render::write_picture(&dir.join(name), &toolbar).unwrap();
        let notice = with_no_windows(dark, 150, true, |r, image, view| {
            let notice = notice_at(r, view.bar, MONITOR, 150, 60_000);
            let v = OverlayView {
                markup: MarkupView {
                    notice: Some(notice),
                    ..MarkupView::default()
                },
                ..with_toast(view, None)
            };
            paint(r, MONITOR, |p| paint_overlay(p, image, &v))
                .crop(toast_picture_area(view.bar.rect, notice.rest))
                .unwrap()
        });
        let name = format!("no-windows-{theme}.png");
        snip_render::write_picture(&dir.join(name), &notice).unwrap();
    }
    // A flyout opening while a toast is up takes its place: Scan text's toast at rest,
    // Quick redact's options 100 ms into their opening with the toast fading out, then open
    // with the toast gone. The selection high on the monitor, so the flyout opens under
    // the toolbar, where the toast is.
    let (from, to) = (Point { x: 500, y: 20 }, Point { x: 1300, y: 120 });
    with_toolbar(true, from, to, |r, image, view, sel| {
        let strip = view.strip.unwrap();
        let options = strip
            .controls
            .iter()
            .find(|c| c.id == ControlId::RedactOptions)
            .unwrap()
            .rect;
        let f = snip_render::flyout(
            snip_render::FlyoutKind::Redact {
                emails: true,
                phones: true,
            },
            options,
            WIDE,
            150,
            &snip_draw::default_style(),
        );
        assert!(
            f.rect
                .intersect(&toolbar_toast(r, strip, sel, 1000).unwrap().rest)
                .is_some()
        );
        let rest = toolbar_toast(r, strip, sel, 1000).unwrap();
        let dismissed = |t: u64| {
            snip_render::bar_toast(
                rest.anchor,
                rest.message,
                snip_render::measure_toast_text(r, rest.message.text, 150).unwrap(),
                WIDE,
                150,
                std::time::Duration::from_millis(t),
                Some(std::time::Duration::from_millis(1000)),
                true,
            )
        };
        let area = {
            let all = rest.area().union(&grow(f.rect, 48)).union(&strip.rect);
            Rect {
                left: (all.left - 24).max(0),
                top: (all.top - 24).max(0),
                right: (all.right + 24).min(WIDE.right),
                bottom: (all.bottom + 24).min(WIDE.bottom),
            }
        };
        let frames = [
            (Some(rest), None, None),
            (
                dismissed(1100),
                Some(&f),
                snip_render::flyout_opening(std::time::Duration::from_millis(100), true),
            ),
            (dismissed(1200), Some(&f), None),
        ];
        assert!(frames[2].0.is_none(), "gone 167 ms after the flyout opened");
        for (i, (toast, flyout, reveal)) in frames.into_iter().enumerate() {
            let motion = Motion {
                flyout_reveal: reveal,
                ..Motion::SETTLED
            };
            let v = OverlayView {
                motion: &motion,
                markup: MarkupView {
                    toast,
                    flyout,
                    ..MarkupView::default()
                },
                ..with_toast(view, None)
            };
            let shot = paint(r, WIDE, |p| paint_overlay(p, image, &v))
                .crop(area)
                .unwrap();
            let name = format!("flyout-dismiss-{}-dark.png", i + 1);
            snip_render::write_picture(&dir.join(name), &shot).unwrap();
        }
    });
}

/// `r` grown by `by` pixels on every side.
fn grow(r: Rect, by: i32) -> Rect {
    Rect {
        left: r.left - by,
        top: r.top - by,
        right: r.right + by,
        bottom: r.bottom + by,
    }
}

#[test]
fn the_extractor_words_show_as_undimmed_lines_in_a_dimmed_area_on_both_paths() {
    let rec = extractor_words();
    let lines = Box::leak(Box::new(snip_render::WordLines::of(&rec)));
    let origin = Point { x: 100, y: 100 };
    with_extractor(
        false,
        |_| snip_render::ExtractorView {
            glow: Some(snip_render::ExtractorGlow {
                opacity: 0.5,
                ..glow_now()
            }),
            marks: true,
            lines: Some((lines, origin)),
        },
        |r, image, view| {
            let whole = paint(r, MONITOR, |p| paint_overlay(p, image, view));
            let original = pattern();
            // Inside a line's box the picture shows as it is; between the lines and
            // outside them, inside the selection, it is dimmed.
            assert_eq!(whole.pixel(150, 140), original.pixel(150, 140));
            assert_eq!(whole.pixel(130, 180), original.pixel(130, 180));
            assert_ne!(whole.pixel(150, 160), original.pixel(150, 160));
            assert_ne!(whole.pixel(350, 250), original.pixel(350, 250));
            // The layers compose into the same picture, but for rounding.
            assert!(compare_layers(r, image, view, &whole) <= 2);
            assert_picture(
                "extractor-lines",
                &whole
                    .crop(Rect {
                        left: 80,
                        top: 80,
                        right: 420,
                        bottom: 320,
                    })
                    .unwrap(),
            );
        },
    );
}

#[test]
fn the_warm_up_leaves_the_bars_shadows_made() {
    // The first overlay after snip starts draws the bars' shadows that the warm-up made
    // with the window's backdrop: its preparation and first frame make none (2026-11-29:
    // about 2 ms of the first opening, the toolbar's and the menus' shadows).
    let (monitor, layout, bar) = scene(0, 0, 150, Mode::Rectangle);
    let r = Renderer::new(Backend::Software).unwrap();
    let backdrop = Backdrop::new(0.6);
    snip_render::warm_up(&r, 150, false, &backdrop).unwrap();
    let made = backdrop.shadows_made();
    assert!(made > 0);
    let selection = Selection::new(Mode::Rectangle, layout, Vec::new(), 8);
    let image = r.image(&pattern()).unwrap();
    let v = view(&selection, &bar, &monitor, &backdrop, None);
    paint(&r, v.monitor, |p| {
        prepare_overlay(p, &image, &v);
        paint_overlay(p, &image, &v);
    });
    assert_eq!(backdrop.shadows_made(), made);
}

#[test]
fn warming_an_opaque_bar_uploads_no_picture() {
    let (_, _, bar) = scene(-800, -600, 150, Mode::Rectangle);
    let r = Renderer::new(Backend::Software).unwrap();
    let backdrop = Backdrop::new(0.6);
    let mut marks = r.offscreen(MONITOR.size()).unwrap();
    snip_render::warm_marks(
        &r,
        &mut marks,
        &bar,
        false,
        design_accent(false),
        false,
        &backdrop,
    )
    .unwrap();
    assert_eq!(r.copies(), (0, 0));
    assert!(backdrop.shadows_made() > 0);
}

#[test]
fn the_prefix_warm_up_paints_the_bars_first_frame_unseen_with_the_windows_backdrop() {
    // At the Win+Shift prefix after an idle spell, the marks layer's first frame is
    // painted off-screen with the window's backdrop: the capture's first frame then makes
    // no shadow, and the warm-up's grey backdrop is gone.
    let (monitor, layout, bar) = scene(0, 0, 150, Mode::Rectangle);
    let r = Renderer::new(Backend::Software).unwrap();
    let backdrop = Backdrop::new(0.6);
    let mut marks = r.offscreen(monitor.bounds.size()).unwrap();
    snip_render::warm_marks(
        &r,
        &mut marks,
        &bar,
        false,
        design_accent(false),
        true,
        &backdrop,
    )
    .unwrap();
    let made = backdrop.shadows_made();
    assert!(made > 0);
    let selection = Selection::new(Mode::Rectangle, layout, Vec::new(), 8);
    let image = r.image(&pattern()).unwrap();
    let v = view(&selection, &bar, &monitor, &backdrop, None);
    let mut p = marks.begin().unwrap();
    paint_marks(&mut p, &image, &v);
    p.finish().unwrap();
    let first = marks.read_back().unwrap();
    assert_eq!(backdrop.shadows_made(), made);
    // The same frame as without the warm-up: nothing of the grey picture is kept.
    let cold = Backdrop::new(0.6);
    let v = view(&selection, &bar, &monitor, &cold, None);
    assert_eq!(
        first.bgra,
        paint(&r, v.monitor, |p| paint_marks(p, &image, &v)).bgra
    );
}

#[test]
fn the_warm_up_and_each_opening_make_the_magnifiers_shadow() {
    // The magnifier while selecting shows from the overlay's opening on: its
    // shadow is made with the bars', in the warm-up and in each opening's preparation, so
    // the entrance's frames make none.
    use snip_render::{Cells, MagnifierView, Readout, magnifier};
    let (monitor, layout, bar) = scene(0, 0, 150, Mode::Rectangle);
    let r = Renderer::new(Backend::Software).unwrap();
    let selection = Selection::new(Mode::Rectangle, layout, Vec::new(), 8);
    let image = r.image(&pattern()).unwrap();
    let at = Point { x: 400, y: 300 };
    let shown = |backdrop: &Backdrop| {
        let mut v = view(&selection, &bar, &monitor, backdrop, None);
        v.markup.magnifier = Some(MagnifierView {
            magnifier: magnifier(at, monitor.bounds, 150),
            cells: Cells::Picture(at),
            readout: Readout::Position(at),
            opacity: 1.0,
        });
        paint(&r, monitor.bounds, |p| paint_overlay(p, &image, &v));
    };
    let warmed = Backdrop::new(0.6);
    snip_render::warm_up(&r, 150, false, &warmed).unwrap();
    let made = warmed.shadows_made();
    shown(&warmed);
    assert_eq!(warmed.shadows_made(), made, "after the warm-up");
    // A window's backdrop without the warm-up: the opening's preparation makes it.
    let fresh = Backdrop::new(0.6);
    let v = view(&selection, &bar, &monitor, &fresh, None);
    paint(&r, monitor.bounds, |p| prepare_overlay(p, &image, &v));
    let made = fresh.shadows_made();
    shown(&fresh);
    assert_eq!(fresh.shadows_made(), made, "after prepare_overlay");
}

/// One refresh at 240 Hz.
const REFRESH: std::time::Duration = std::time::Duration::from_nanos(1_000_000_000 / 240);

/// The pattern's two windows as Window mode finds them, topmost (the dark one) first.
fn pattern_windows() -> Vec<WindowInfo> {
    let window = |id, left, top, right, bottom| WindowInfo {
        id,
        bounds: Rect {
            left,
            top,
            right,
            bottom,
        },
        title: String::new(),
    };
    vec![window(2, 360, 60, 740, 360), window(1, 60, 160, 460, 520)]
}

/// `pictures`, all of one size, side by side in rows of `across`.
fn sheet(pictures: &[Bitmap], across: usize) -> Bitmap {
    let (w, h) = (pictures[0].size.w as usize, pictures[0].size.h as usize);
    let down = pictures.len().div_ceil(across);
    let size = Size {
        w: (w * across) as u32,
        h: (h * down) as u32,
    };
    let mut out = Bitmap::new(size);
    let stride = w * across * 4;
    for (i, b) in pictures.iter().enumerate() {
        let (x0, y0) = ((i % across) * w, (i / across) * h);
        for y in 0..h {
            let to = (y0 + y) * stride + x0 * 4;
            out.bgra[to..to + w * 4].copy_from_slice(&b.bgra[y * w * 4..(y + 1) * w * 4]);
        }
    }
    out
}

/// The whole overlay over the pattern with the selection's marks as `marks` has them.
#[allow(clippy::too_many_arguments)]
fn magnet_frame(
    target: &mut snip_render::Target,
    image: &Image,
    selection: &Selection,
    bar: &Bar,
    monitor: &Monitor,
    backdrop: &Backdrop,
    dark: bool,
    marks: snip_render::SelectionMotion,
    label: Option<String>,
) -> Bitmap {
    let mut v = view(selection, bar, monitor, backdrop, label);
    v.dark = dark;
    v.accent = design_accent(dark);
    let motion = Motion {
        marks,
        ..Motion::SETTLED
    };
    v.motion = &motion;
    v.markup.label_fade = marks.label_fade;
    paint_into(target, monitor.bounds, |p| paint_overlay(p, image, &v))
}

/// The "Magnet" design: the solid line flies to the window under the pointer on the spring,
/// and the light (the dim's hole) flies with it as one piece (refreshes 0, 2, 6, 12, 24 and
/// 48 at 240 Hz, at 60 a second). A click opens the line into the selection's dashes, which take
/// one step, while the handles grow and the size label fades in (0, 20, 46, 83, 167 and
/// 400 ms after it).
#[test]
fn magnet_pictures() {
    use snip_render::SelectionAnimations;
    use std::time::{Duration, Instant};
    let r = Renderer::new(Backend::Software).unwrap();
    let image = r.image(&pattern()).unwrap();
    let original = pattern();
    let backdrop = Backdrop::new(0.6);
    let (monitor, layout, bar) = scene(0, 0, 100, Mode::Window);
    let mut target = r.offscreen(monitor.bounds.size()).unwrap();
    let start = Instant::now();
    for dark in [true, false] {
        let theme = if dark { "dark" } else { "light" };
        let mut selection = Selection::new(Mode::Window, layout.clone(), pattern_windows(), 8);
        let mut marks = SelectionAnimations::new(true);
        selection.on_pointer(Pointer::Move(Point { x: 120, y: 450 }));
        marks.update(&selection, 100, start);
        let crossed = start + Duration::from_secs(1);
        selection.on_pointer(Pointer::Move(Point { x: 600, y: 200 }));
        marks.update(&selection, 100, crossed);
        let glide: Vec<Bitmap> = [0, 2, 6, 12, 24, 48]
            .map(|n| {
                let m = marks.motion(crossed + REFRESH * n);
                magnet_frame(
                    &mut target,
                    &image,
                    &selection,
                    &bar,
                    &monitor,
                    &backdrop,
                    dark,
                    m,
                    None,
                )
            })
            .into();
        // In the frame of the change the light is still on the light window; seated, on the
        // dark one, as when nothing moves. The line is the compositor's zone line, which no
        // layer painted here draws.
        assert_ne!(glide[0].pixel(600, 250), original.pixel(600, 250));
        assert_eq!(glide[0].pixel(100, 300), original.pixel(100, 300));
        assert_eq!(glide[5].pixel(600, 250), original.pixel(600, 250));
        let still = snip_render::SelectionMotion::SETTLED;
        let settled = magnet_frame(
            &mut target,
            &image,
            &selection,
            &bar,
            &monitor,
            &backdrop,
            dark,
            still,
            None,
        );
        assert_eq!(glide[5], settled);
        // Mid-flight the compositor's bands hold the zone line's rectangle, on whole pixels,
        // and the layers compose to the whole picture.
        let m = marks.motion(crossed + REFRESH * 6);
        let line = snip_geometry::RectF::from(m.zone.expect("in flight").rect);
        let bands = dim_bands(&selection, &m, monitor.bounds).expect("bands");
        let hole = snip_geometry::RectF {
            left: bands[2].right as f32,
            top: bands[0].bottom as f32,
            right: bands[3].left as f32,
            bottom: bands[1].top as f32,
        };
        assert_eq!(hole, line);
        let mut v = view(&selection, &bar, &monitor, &backdrop, None);
        let motion = Motion {
            marks: m,
            ..Motion::SETTLED
        };
        v.motion = &motion;
        let d = layered_difference(&r, &image, &v);
        assert!(d <= 2, "mid-flight: off by {d}");
        assert_picture(&format!("magnet-glide-{theme}"), &sheet(&glide, 3));

        selection.on_pointer(Pointer::Down(Point { x: 600, y: 200 }));
        let outcome = selection.on_pointer(Pointer::Up(Point { x: 600, y: 200 }));
        assert!(matches!(outcome, Outcome::Selected(_)), "{outcome:?}");
        let clicked = crossed + Duration::from_millis(500);
        marks.update(&selection, 100, clicked);
        let commit: Vec<Bitmap> = [0, 20, 46, 83, 167, 400]
            .map(|ms| {
                let m = marks.motion(clicked + Duration::from_millis(ms));
                let label = Some("380 x 300".to_string());
                magnet_frame(
                    &mut target,
                    &image,
                    &selection,
                    &bar,
                    &monitor,
                    &backdrop,
                    dark,
                    m,
                    label,
                )
            })
            .into();
        // At rest the click's selection looks as it always has.
        let settled = magnet_frame(
            &mut target,
            &image,
            &selection,
            &bar,
            &monitor,
            &backdrop,
            dark,
            snip_render::SelectionMotion::SETTLED,
            Some("380 x 300".to_string()),
        );
        assert_eq!(commit[5], settled);
        assert_picture(&format!("magnet-commit-{theme}"), &sheet(&commit, 3));
    }
}

/// A freeform shape just closed: its closing stretch draws from the last point to the
/// first and its inside lights up, then it is the selected shape as ever.
#[test]
fn a_closed_freeform_shape_lights_up() {
    use snip_render::SelectionAnimations;
    use std::time::{Duration, Instant};
    let r = Renderer::new(Backend::Software).unwrap();
    let image = r.image(&pattern()).unwrap();
    let original = pattern();
    let backdrop = Backdrop::new(0.6);
    let (monitor, layout, bar) = scene(0, 0, 100, Mode::Freeform);
    let mut target = r.offscreen(monitor.bounds.size()).unwrap();
    let mut selection = Selection::new(Mode::Freeform, layout, Vec::new(), 8);
    let mut marks = SelectionAnimations::new(true);
    let now = Instant::now();
    selection.on_pointer(Pointer::Down(Point { x: 200, y: 150 }));
    for p in [(500, 160), (560, 420), (240, 460), (180, 300)] {
        selection.on_pointer(Pointer::Move(Point { x: p.0, y: p.1 }));
    }
    marks.update(&selection, 100, now);
    let outcome = selection.on_pointer(Pointer::Up(Point { x: 180, y: 300 }));
    assert!(matches!(outcome, Outcome::Selected(_)), "{outcome:?}");
    marks.update(&selection, 100, now);
    let mut at = |ms: u64| {
        let m = marks.motion(now + Duration::from_millis(ms));
        magnet_frame(
            &mut target,
            &image,
            &selection,
            &bar,
            &monitor,
            &backdrop,
            true,
            m,
            None,
        )
    };
    let inside = (380, 300);
    let (start, half, done) = (at(0), at(40), at(400));
    let red = |b: &Bitmap| b.pixel(inside.0, inside.1).unwrap()[2];
    let lit = original.pixel(inside.0, inside.1).unwrap()[2];
    // Dim at first, lighter on the way, as the picture once lit.
    assert!(
        red(&start) < red(&half) && red(&half) < lit,
        "{} {} {lit}",
        red(&start),
        red(&half)
    );
    assert_eq!(red(&done), lit);
    assert_picture("magnet-freeform-dark", &sheet(&[start, half, done], 3));
}
