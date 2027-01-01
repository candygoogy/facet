use super::*;

pub(in crate::editor_window) fn editor() -> Editor {
    let mut picture = Bitmap::new(Size { w: 256, h: 128 });
    picture.bgra.as_chunks_mut::<4>().0.fill([0, 0, 255, 255]);
    with_picture(picture)
}

fn with_picture(picture: Bitmap) -> Editor {
    Editor::finish_open(
        HWND::default(),
        Rc::new(Renderer::new(Backend::Software).unwrap()),
        (Arc::new(picture), None),
        None,
        &EditorOptions {
            show: false,
            auto_copy: false,
            animations: Some(false),
            acrylic: Some(false),
            ..Default::default()
        },
        Instant::now(),
        EditorForegroundHooks::default(),
    )
    .unwrap()
}

fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
    Rect {
        left,
        top,
        right,
        bottom,
    }
}

fn paint(s: &mut State) -> Bitmap {
    s.check_preview();
    let mut target = s.target.take().unwrap();
    s.paint_into(&mut target, None).unwrap();
    let pixels = target.read_back().unwrap();
    s.target = Some(target);
    pixels
}

#[test]
fn resize_closes_both_panels_and_reopening_uses_the_current_width() {
    for spot in [false, true] {
        for fitted in [false, true] {
            // Leave room for the manual pan even at the widest size.
            let e = with_picture(Bitmap::new(Size { w: 1400, h: 700 }));
            let mut s = e.state.borrow_mut();
            s.scale = 100;
            s.client = Size { w: 980, h: 610 };
            s.relayout();
            s.fit();
            if !fitted {
                s.set_view(Zoom { factor: 1. }, PointF { x: -40., y: 48. });
            }
            for width in [979, 980, 1200, 806] {
                if spot {
                    s.toggle_spot()
                } else {
                    s.expand_frame()
                }
                s.place_frame_panel();
                let f = s.markup.flyout.as_ref().unwrap();
                let expected = if s.client.w < 980 {
                    232
                } else if spot {
                    266
                } else {
                    342
                };
                assert_eq!(f.rect.width(), expected);
                let before = s.shown();
                let now = Instant::now();
                s.frame_clock = Some(now);
                s.animations_changed(true);
                s.client.w = width;
                s.relayout();
                s.place_frame_panel();
                assert!(s.markup.flyout.is_none());
                assert_eq!(s.frame_area(), s.canvas());
                assert_eq!(s.frame_before(now).sheet, before);
                assert!(!s.frame_running(now + Duration::from_millis(250)));
                assert_eq!(s.fitted, fitted);
                if fitted {
                    assert_eq!(
                        s.zoom,
                        Zoom::fit(s.output_size(), fit_viewport(s.canvas(), 100))
                    );
                } else {
                    assert_eq!(s.shown(), before);
                }
                s.animations_changed(false);
            }
        }
    }
}

#[test]
fn a_part_partly_behind_the_narrow_panel_stays_whole_and_repeats() {
    use snip_geometry::{Zone, ZoneKind, ZoneTree};
    let bounds = rect(0, 0, 1200, 900);
    let part = |rect, control| Zone {
        rect,
        control,
        kind: ZoneKind::Part,
        depth: 0,
        raw_depth: 0,
    };
    let section = rect(350, 110, 680, 320);
    let tab = rect(215, 350, 312, 435);
    let tree = ZoneTree::new(
        bounds,
        [
            part(rect(0, 60, 980, 810), 50_030),
            part(rect(160, 80, 900, 520), 50_026),
            part(section, 52_026),
            part(rect(420, 130, 515, 210), 50_019),
            part(tab, 50_019),
        ],
    );
    let e = with_picture(Bitmap::new(bounds.size()));
    let mut s = e.state.borrow_mut();
    s.captured_parts = Some(crate::overlay_window::Parts::from_tree(bounds, tree));
    s.scale = 100;
    s.client = Size { w: 806, h: 610 };
    s.relayout();
    s.toggle_spot();
    s.place_frame_panel();
    let click = |s: &mut State, x, y, shift| {
        let (at, mods) = (Point { x, y }, Mods { shift });
        s.mouse_move(at, mods, Default::default());
        s.left_down(at, mods);
        s.left_up(at, mods);
        s.place_frame_panel();
    };
    let lights = |s: &State| -> Vec<Rect> {
        let spot = s.markup.doc.spotlight();
        spot.map_or_else(Vec::new, |l| l.lights.iter().map(|l| l.rect).collect())
    };
    let zoom = Zoom { factor: 1. };
    let (all, behind) = (PointF { x: -180., y: 48. }, PointF { x: 0., y: 48. });
    for shift in [false, true] {
        // Chosen in full view, picked again while the panel covers its end.
        s.set_view(zoom, all);
        click(&mut s, 80, 430, false);
        click(&mut s, 210, 330, true);
        assert_eq!(lights(&s), [tab, section]);
        s.set_view(zoom, behind);
        click(&mut s, 390, 330, shift);
        assert_eq!(lights(&s), [tab]);
        // The other way round.
        click(&mut s, 390, 330, true);
        assert_eq!(lights(&s), [tab, section]);
        s.set_view(zoom, all);
        click(&mut s, 210, 330, shift);
        assert_eq!(lights(&s), [tab]);
        s.spot_item(SpotItem::Clear, Point::default());
    }
    // An enabled step still works after the panel is opened again.
    s.set_view(zoom, behind);
    click(&mut s, 390, 330, false);
    s.leave_spot();
    s.place_frame_panel();
    s.toggle_spot();
    s.place_frame_panel();
    let FlyoutKind::Spotlight(panel) = s.markup.flyout.as_ref().unwrap().kind else {
        panic!()
    };
    assert!(panel.steps[1]);
    s.spot_item(SpotItem::Larger, Point::default());
    assert_eq!(lights(&s), [rect(160, 80, 900, 520)]);
}

#[test]
fn narrow_panel_spotlight_clips_the_draft_and_release_to_the_viewport() {
    let e = with_picture(Bitmap::new(Size { w: 1200, h: 900 }));
    let mut s = e.state.borrow_mut();
    s.scale = 100;
    s.client = Size { w: 806, h: 610 };
    s.relayout();
    s.toggle_spot();
    s.place_frame_panel();
    s.set_view(Zoom { factor: 1. }, PointF { x: 0., y: 48. });
    let start = Point { x: 510, y: 420 };
    let end = Point { x: 670, y: 500 };
    assert!(!s.on_picture(end));
    let expected = rect(510, 372, 550, 452);
    for moved in [false, true] {
        s.left_down(start, Mods::default());
        if moved {
            s.mouse_move(end, Mods::default(), MK_LBUTTON);
            assert_eq!(s.spot.as_ref().unwrap().drag.unwrap().area, Some(expected));
        }
        s.left_up(end, Mods::default());
        assert_eq!(s.markup.doc.spotlight().unwrap().lights[0].rect, expected);
        s.spot_item(SpotItem::Clear, Point::default());
    }
    // A pan or zoom that hides only the far end of the draft cancels it,
    // whether the button is let go or the drag ends for a copy or save.
    for output in [false, true] {
        for zoom in [false, true] {
            s.set_view(Zoom { factor: 1. }, PointF { x: -180., y: 48. });
            let end = Point { x: 540, y: 530 };
            s.left_down(Point { x: 300, y: 420 }, Mods::default());
            s.mouse_move(end, Mods::default(), MK_LBUTTON);
            assert!(s.spot.as_ref().unwrap().drag.unwrap().area.is_some());
            if zoom {
                s.set_view(Zoom { factor: 1.2 }, PointF { x: -180., y: 48. });
            } else {
                s.set_view(Zoom { factor: 1. }, PointF { x: -84., y: 48. });
            }
            if output {
                s.finish_drag();
            } else {
                s.left_up(end, Mods::default());
            }
            assert!(!s.dragging_light());
            assert!(s.markup.doc.spotlight().is_none());
        }
    }
    // One whose edge lands exactly on the viewport's edge is still in view,
    // also where zooming about the pointer left the pan at a fraction.
    for step in 0..50 {
        s.set_view(Zoom { factor: 1. }, PointF { x: 0., y: 48. });
        let x = 33 + step * 11;
        s.zoom_by(
            1,
            PointF {
                x: x as f32,
                y: 250.,
            },
        );
        assert_eq!(s.zoom.factor, 1.1);
        assert_eq!(s.spot_bounds().right, 500 + x / 11, "from {x}");
    }
    s.set_view(Zoom { factor: 1. }, PointF { x: 0., y: 48. });
    // A zoom that moves the anchor out of sight cancels the draft.
    s.left_down(start, Mods::default());
    s.mouse_move(end, Mods::default(), MK_LBUTTON);
    s.set_view(Zoom { factor: 2. }, PointF { x: 0., y: 48. });
    s.left_up(end, Mods::default());
    assert!(!s.dragging_light());
    assert!(s.markup.doc.spotlight().is_none());
}

#[test]
fn narrow_panel_spotlight_keyboard_uses_the_visible_source() {
    let e = with_picture(Bitmap::new(Size { w: 1200, h: 900 }));
    let mut s = e.state.borrow_mut();
    s.scale = 100;
    s.client = Size { w: 806, h: 610 };
    s.relayout();
    s.toggle_spot();
    s.place_frame_panel();
    s.set_view(Zoom { factor: 1. }, PointF { x: 0., y: 48. });
    s.flyout_focus = Some(ControlId::SpotItem(SpotItem::Blur));
    assert!(s.focus_key(VK_TAB.0, ArrowMods::default(), false));
    let at = s.spot.as_ref().unwrap().keyboard.unwrap();
    assert_eq!(at, Point { x: 275, y: 281 });
    assert!(s.focus_key(VK_SPACE.0, ArrowMods::default(), false));
    for _ in 0..32 {
        for key in [VK_RIGHT, VK_DOWN] {
            assert!(s.focus_key(
                key.0,
                ArrowMods {
                    ctrl: true,
                    ..Default::default()
                },
                false
            ));
        }
    }
    let expected = rect(275, 281, 549, 561);
    assert_eq!(s.spot.as_ref().unwrap().drag.unwrap().area, Some(expected));
    assert!(s.focus_key(VK_SPACE.0, ArrowMods::default(), false));
    assert_eq!(s.markup.doc.spotlight().unwrap().lights[0].rect, expected);
    // Changing the view may hide a saved light but never rewrites it.
    s.set_view(Zoom { factor: 2. }, PointF { x: 0., y: 48. });
    assert_eq!(s.markup.doc.spotlight().unwrap().lights[0].rect, expected);
    assert!(s.spot.as_ref().unwrap().keyboard.is_none());
}

#[test]
fn narrow_panel_thumb_press_preserves_an_exact_keyboard_value() {
    use snip_render::{FrameItem, FrameSlider};
    for w in [806, 1200] {
        let e = editor();
        let mut s = e.state.borrow_mut();
        s.scale = 100;
        s.client = Size { w, h: 420 };
        s.relayout();
        s.fit();
        s.frame_style.look = snip_settings::frame::Look::Colour;
        s.frame_style.colour = 5;
        s.frame_style.custom = [254, 211, 213];
        s.toggle_frame();
        s.expand_frame();
        s.place_frame_panel();
        let id = ControlId::FrameItem(FrameItem::Slider(FrameSlider::Red));
        let slider = s.markup.flyout.as_ref().unwrap().slider_for(id).unwrap();
        let r = slider.thumb;
        for x in [(r.left + r.right) / 2, r.left + 1] {
            let p = Point {
                x,
                y: (r.top + r.bottom) / 2,
            };
            s.left_down(p, Mods::default());
            if x == r.left + 1 {
                s.mouse_move(p, Mods::default(), MK_LBUTTON);
            }
            s.left_up(p, Mods::default());
            assert_eq!(s.frame_style.custom[0], 254, "width {w}, x={x}");
        }
        let p = Point {
            x: slider.track.left,
            y: slider.track.top,
        };
        s.left_down(
            Point {
                x: (r.left + r.right) / 2,
                y: p.y,
            },
            Mods::default(),
        );
        s.left_up(p, Mods::default());
        assert_eq!(s.frame_style.custom[0], 0);
        s.toggle_spot();
        s.place_frame_panel();
        let id = ControlId::SpotItem(SpotItem::Dim);
        let dim = |s: &State| s.markup.flyout.as_ref().unwrap().slider_for(id).unwrap();
        let original = dim(&s);
        let p = Point {
            x: original.thumb.left + 1,
            y: original.track.top,
        };
        s.left_down(p, Mods::default());
        s.left_up(p, Mods::default());
        assert_eq!(dim(&s).value, original.value);
    }
}

// The board's 809 by 615 window has an 806 by 583 client, and a
// 778 by 648 capture with 52 source pixels of frame on each side.
#[test]
fn narrow_panels_share_the_full_fitted_picture() {
    let e = with_picture(Bitmap::new(Size { w: 882, h: 752 }));
    let mut s = e.state.borrow_mut();
    s.scale = 150;
    s.client = Size { w: 1209, h: 875 };
    s.relayout();
    s.fit();
    let closed = s.shown();
    assert_eq!(((closed.right - closed.left) / 1.5).round(), 515.);
    s.expand_frame();
    s.place_frame_panel();
    let frame = s.shown();
    assert_eq!(frame.right - frame.left, closed.right - closed.left);
    assert_eq!(frame.top, closed.top);
    assert!(frame.left >= 0. && frame.left < closed.left);
    let panel = s.markup.flyout.as_ref().unwrap().rect;
    assert_eq!(frame.right.ceil() as i32, panel.left - s.px(12.));
    assert_eq!(panel.width(), 348);
    s.toggle_spot();
    s.place_frame_panel();
    assert_eq!(s.markup.flyout.as_ref().unwrap().rect.left, panel.left);
    assert_eq!(s.shown(), frame);
    assert!(!s.frame_running(Instant::now()));
    s.leave_spot();
    s.place_frame_panel();
    assert_eq!(s.shown(), closed);
}

#[test]
fn wide_panels_keep_their_original_fit_and_position() {
    let e = with_picture(Bitmap::new(Size { w: 1600, h: 900 }));
    let mut s = e.state.borrow_mut();
    s.scale = 100;
    s.client = Size { w: 1200, h: 720 };
    s.relayout();
    let wide = |s: &State, width| {
        let area = rect(0, 48, 1200 - width - 24, 720);
        assert_eq!(s.frame_area(), area);
        let zoom = Zoom::fit(s.output_size(), fit_viewport(area, 100));
        let extent = (1600. * zoom.factor, 900. * zoom.factor);
        assert_eq!(s.zoom, zoom);
        assert_eq!(s.pan, clamp_pan(PointF::default(), extent, area));
    };
    s.toggle_spot();
    s.place_frame_panel();
    wide(&s, 266);
    s.expand_frame();
    s.place_frame_panel();
    wide(&s, 342);
}

#[test]
fn narrow_panel_switch_does_not_restart_the_picture_motion() {
    let e = with_picture(Bitmap::new(Size { w: 600, h: 400 }));
    let mut s = e.state.borrow_mut();
    s.scale = 100;
    s.client = Size { w: 806, h: 583 };
    s.relayout();
    s.fit();
    let closed = s.shown();
    let start = Instant::now();
    s.frame_clock = Some(start);
    s.animations_changed(true);
    s.expand_frame();
    s.place_frame_panel();
    s.collect_changes();
    let open = s.shown();
    assert_eq!(s.frame_before(start).sheet, closed);
    let mid = start + Duration::from_millis(75);
    let moving = s.frame_before(mid).sheet;
    assert!(open.left < moving.left && moving.left < closed.left);
    s.frame_clock = Some(mid);
    s.toggle_spot();
    s.place_frame_panel();
    s.collect_changes();
    assert_eq!(s.frame_before(mid).sheet, moving);
    assert!(s.flyout_motion.ghost(mid).is_some());
    assert!(s.flyout_motion.running(mid));
    let end = start + Duration::from_millis(170);
    assert!(!s.frame_running(end));
    assert_eq!(s.shown(), open);
    s.frame_clock = Some(end);
    s.leave_spot();
    s.place_frame_panel();
    assert!(s.frame_running(end));
    s.animations_changed(false);
    assert!(!s.frame_running(end));
    assert_eq!(s.frame_before(end).sheet, closed);
}

#[test]
fn narrow_panel_keeps_small_pictures_centred_and_zoomed_pictures_clear() {
    let e = editor();
    let mut s = e.state.borrow_mut();
    s.scale = 100;
    s.client = Size { w: 806, h: 583 };
    s.relayout();
    s.fit();
    let small = s.shown();
    s.toggle_spot();
    s.place_frame_panel();
    assert_eq!(s.shown(), small);
    s.zoom_slider_to(3.);
    let edge = s.frame_area().right;
    let y = (s.canvas().top + s.canvas().bottom) / 2;
    // Sample the canvas before painting the flyout's translucent shadow.
    let mut target = s.renderer.offscreen(s.client).unwrap();
    let mut p = target.begin().unwrap();
    s.paint_canvas_layer(&mut p, None, None, None);
    p.finish().unwrap();
    let pixels = target.read_back().unwrap();
    for (x, visible) in [(edge - 1, true), (edge + 1, false)] {
        assert_eq!(s.on_picture(Point { x, y }), visible);
        assert_eq!(
            pixels.pixel(x as u32, y as u32).unwrap() == [0, 0, 255, 255],
            visible
        );
    }
}

#[test]
fn narrow_panel_fits_a_panorama_even_below_the_manual_zoom_floor() {
    let e = with_picture(Bitmap::new(Size { w: 6144, h: 256 }));
    let mut s = e.state.borrow_mut();
    s.scale = 100;
    s.client = Size { w: 806, h: 583 };
    s.relayout();
    s.fit();
    let closed = s.shown();
    s.toggle_spot();
    s.place_frame_panel();
    let beside = s.shown();
    assert_eq!(beside.left, 12.);
    assert_eq!(beside.right, 550.);
    // Neither zooming out further nor scrolling a picture that fits
    // should lose the automatic fit or increase the zoom.
    let centre = s.canvas_centre();
    s.zoom_by(-1, centre);
    let zoom = s.zoom;
    s.set_view(zoom, PointF::default());
    assert_eq!(s.shown(), beside);
    s.leave_spot();
    s.place_frame_panel();
    assert_eq!(s.shown(), closed);
}

#[test]
fn narrow_panel_spotlight_tracks_follow_focus_and_pointer() {
    let e = editor();
    let mut s = e.state.borrow_mut();
    s.scale = 100;
    s.client = Size { w: 806, h: 336 };
    s.relayout();
    s.toggle_spot();
    s.place_frame_panel();
    let id = ControlId::SpotItem(SpotItem::Blur);
    let slider = |s: &State| s.markup.flyout.as_ref().unwrap().slider_for(id).unwrap();
    let track = slider(&s).track;
    let p = Point {
        x: track.right,
        y: track.top,
    };
    s.left_down(p, Mods::default());
    s.left_up(p, Mods::default());
    assert_eq!(slider(&s).value, 100.);
    s.flyout_focus = Some(id);
    assert!(s.focus_key(VK_LEFT.0, ArrowMods::default(), false));
    assert_eq!(slider(&s).value, 99.);
    assert!(!s.spot_wheel(p, 120));
}

#[test]
fn narrow_panels_keep_the_same_tab_order_tooltips_and_spoken_names() {
    let e = editor();
    let mut s = e.state.borrow_mut();
    s.scale = 100;
    for id in [ControlId::Frame, ControlId::Spotlight] {
        s.client = Size { w: 1200, h: 720 };
        s.relayout();
        if id == ControlId::Frame {
            s.frame_style.look = snip_settings::frame::Look::Colour;
            s.frame_style.colour = 5;
            s.click_toolbar(id, false);
        }
        s.click_toolbar(id, false);
        let order = |s: &State| {
            s.markup
                .flyout
                .as_ref()
                .unwrap()
                .controls
                .iter()
                .map(|c| (c.id, c.state, c.tooltip, crate::uia::spoken(c, false)))
                .collect::<Vec<_>>()
        };
        let wide = order(&s);
        s.client = Size { w: 806, h: 336 };
        s.relayout();
        s.click_toolbar(id, false);
        assert_eq!(order(&s), wide);
        s.focus_flyout(None);
        for (item, state, _, (name, _)) in wide {
            assert!(!name.is_empty());
            if state != ControlState::Disabled {
                assert_eq!(s.flyout_focus, Some(item));
                assert!(s.focus_key(VK_TAB.0, ArrowMods::default(), false));
            }
        }
    }
}

#[test]
fn wheel_selected_tab_survives_pointer_and_keyboard_placement() {
    use snip_geometry::{Zone, ZoneKind, ZoneTree};
    let bounds = rect(0, 0, 1000, 800);
    let tab = rect(170, 90, 300, 150);
    let post = rect(210, 80, 640, 210);
    let part = |rect, control| Zone {
        rect,
        control,
        kind: ZoneKind::Part,
        depth: 0,
        raw_depth: 0,
    };
    // The tab crosses the post and only appears in the expanded wheel list.
    let tree = ZoneTree::new(
        bounds,
        [
            part(rect(0, 80, 980, 800), 50_030),
            part(rect(0, 80, 965, 178), 50_026),
            part(tab, 50_019),
            part(rect(210, 80, 950, 800), 51_026),
            part(post, 52_026),
        ],
    );
    let parts = crate::overlay_window::Parts::from_tree(bounds, tree);
    for (keyboard, key) in [
        (false, None),
        (true, Some(VK_RETURN)),
        (true, Some(VK_SPACE)),
        (true, None),
    ] {
        let mut picture = Bitmap::new(bounds.size());
        picture.bgra.fill(255);
        let e = with_picture(picture);
        let mut s = e.state.borrow_mut();
        s.captured_parts = Some(parts.clone());
        s.toggle_spot();
        s.place_frame_panel();
        s.zoom_slider_to(1.);
        let view = s.view();
        let point = |x, y| {
            let q = view.point(PointF { x, y });
            Point {
                x: q.x.floor() as i32,
                y: q.y.floor() as i32,
            }
        };
        let p = point(240.5, 110.5);
        let size = |s: &State| match s.markup.flyout.as_ref().unwrap().kind {
            FlyoutKind::Spotlight(panel) => panel.size,
            _ => panic!(),
        };
        s.spot_move(Some(p));
        assert_eq!(size(&s), post.size());
        if keyboard {
            s.flyout_focus = Some(ControlId::SpotItem(SpotItem::Blur));
            assert!(s.focus_key(VK_TAB.0, ArrowMods::default(), false));
            assert!(s.spot.as_ref().unwrap().keyboard.is_some());
        }
        assert!(s.spot_wheel(p, -120));
        assert_eq!(size(&s), tab.size());
        assert_eq!(s.spot.as_ref().unwrap().current.unwrap().rect, tab);
        if let Some(key) = key {
            assert!(s.focus_key(key.0, ArrowMods::default(), false));
            if key == VK_SPACE {
                assert!(s.focus_key(key.0, ArrowMods::default(), false));
            }
        } else {
            s.left_down(p, Mods::default());
            s.left_up(p, Mods::default());
        }
        assert_eq!(s.markup.doc.spotlight().unwrap().lights[0].rect, tab);
        assert_eq!(size(&s), tab.size());
        let canvas = paint(&mut s);
        let png = snip_output::encode_png(&s.output_pixels().unwrap());
        let output = snip_output::encode::decode_png(&png).unwrap();
        for (x, expected) in [(190, 255), (500, 102)] {
            let q = point(x as f32 + 0.5, 120.5);
            assert_eq!(canvas.pixel(q.x as u32, q.y as u32).unwrap()[2], expected);
            assert_eq!(output.pixel(x, 120).unwrap()[2], expected);
        }
    }
}

fn sample_box_edge(s: &mut State, hidden: Rect, zoom: f32) -> Bitmap {
    s.zoom_slider_to(zoom);
    let view = s.view();
    // Cut six picture pixels off the left of the box.
    let pan = PointF {
        x: s.pan.x
            - view
                .point(PointF {
                    x: (hidden.left + 6) as f32,
                    y: 0.,
                })
                .x,
        y: s.pan.y + s.canvas().top as f32 - view.offset.y,
    };
    let z = s.zoom;
    s.set_view(z, pan);
    let box_on_screen = s.on_screen(hidden);
    assert!(box_on_screen.left < 0. && box_on_screen.right > 0.);
    let area = box_on_screen
        .grow(6.)
        .whole_pixels()
        .intersect(&s.canvas())
        .unwrap();
    assert!(area.top < box_on_screen.top as i32);
    paint(s).crop(area).unwrap()
}

fn moved_box_views(
    red: u8,
    frame: bool,
    blur: bool,
    spot: Option<u8>,
) -> (Bitmap, Bitmap, [Bitmap; 4]) {
    use snip_draw::{Blur, BlurLook, Object, Redaction};
    let hidden = rect(50, 23, 81, 91);
    let redaction = |r: Rect| Object::Redaction(Redaction { rect: r.into() });
    let mut picture = Bitmap::new(Size { w: 1024, h: 128 });
    picture.bgra.as_chunks_mut::<4>().0.fill([0, 0, 0, 255]);
    for y in hidden.top..hidden.bottom {
        for x in hidden.left..hidden.right {
            picture.bgra[((y * 1024 + x) * 4 + 2) as usize] = red;
        }
    }
    let e = with_picture(picture);
    let mut s = e.state.borrow_mut();
    s.client = Size { w: 540, h: 520 };
    s.target = Some(s.renderer.offscreen(s.client).unwrap());
    s.relayout();
    if frame {
        s.frame_style.shadow = 0;
        s.frame_item(snip_render::FrameItem::Toggle, Point::default());
        assert!(s.markup.doc.frame().is_some());
    }
    if blur {
        s.markup.doc.add(Object::Blur(Blur {
            rect: rect(81, 23, 147, 91).into(),
            strength: 5,
            look: BlurLook::Blur,
        }));
    }
    if let Some(blur) = spot {
        s.markup.doc.set_spotlight(
            Spotlight {
                dim: 60,
                blur,
                lights: vec![Light {
                    rect: rect(37, 13, 105, 73),
                    part: None,
                }],
            },
            false,
        );
        s.spot_history(true);
    }
    let id = s.markup.doc.add(redaction(rect(187, 3, 218, 71)));
    assert!(s.markup.doc.replace(id, redaction(hidden)));
    let moved = sample_box_edge(&mut s, hidden, 2.);
    s.key(EditorKey::Undo);
    let uncovered = sample_box_edge(&mut s, hidden, 2.);
    s.zoom_slider_to(1.);
    s.key(EditorKey::Redo);
    (
        uncovered,
        moved,
        [2., 1.5, 3., 4.].map(|z| sample_box_edge(&mut s, hidden, z)),
    )
}

#[test]
fn zoomed_canvas_edge_never_samples_under_a_moved_black_box() {
    for frame in [false, true] {
        for blur in [false, true] {
            for spot in [None, Some(0), Some(100)] {
                let (black, moved_black, redo_black) = moved_box_views(0, frame, blur, spot);
                let (red, moved_red, redo_red) = moved_box_views(255, frame, blur, spot);
                assert!(black != red, "Undo must expose the control patch");
                assert!(moved_black == moved_red);
                assert!(
                    redo_black == redo_red,
                    "frame={frame} blur={blur} spot={spot:?}"
                );
            }
        }
    }
}

#[test]
fn transfer_names_follow_save_as_without_making_the_import_a_target() {
    let e = editor();
    e.set_imported_name(Some(Arc::from("旅.jpg")));
    assert_eq!(e.transfer_name().as_deref(), Some("旅.jpg"));
    assert!(e.state.borrow().file.is_none());
    e.state.borrow_mut().file = Some("folder/saved.png".into());
    assert_eq!(e.transfer_name().as_deref(), Some("saved.png"));
}

#[test]
fn frame_button_adds_then_opens_and_closes_without_changing_the_picture() {
    let e = editor();
    let mut s = e.state.borrow_mut();
    let id = ControlId::Frame;
    s.toggle_spot();
    keyboard_drag(&mut s);
    s.click_toolbar(id, false);
    assert!(!s.dragging_light() && !s.spotting());
    assert!(s.markup.doc.frame().is_some() && s.markup.flyout.is_none());
    let revision = s.markup.doc.revision();
    s.click_toolbar(id, false);
    assert!(matches!(
        s.markup.flyout.as_ref().map(|f| f.kind),
        Some(FlyoutKind::Frame(_))
    ));
    s.click_toolbar(id, false);
    assert!(s.markup.flyout.is_none());
    assert_eq!(s.markup.doc.revision(), revision);
    s.key(EditorKey::Undo);
    assert!(s.markup.doc.frame().is_none());
}

#[test]
fn keyboard_walks_frame_options_and_the_switch_removes_the_frame() {
    use snip_render::FrameItem;
    let e = editor();
    let mut s = e.state.borrow_mut();
    let button = ControlId::Frame;
    let rect = s
        .markup
        .shown_toolbar()
        .unwrap()
        .controls
        .iter()
        .find(|c| c.id == button)
        .unwrap()
        .rect;
    s.right_up(Point {
        x: (rect.left + rect.right) / 2,
        y: (rect.top + rect.bottom) / 2,
    });
    assert!(s.markup.doc.frame().is_none() && s.markup.flyout.is_none());
    s.row_focus = Some(ControlId::Spotlight);
    assert!(s.focus_key(VK_RIGHT.0, ArrowMods::default(), false));
    assert_eq!(s.row_focus, Some(button));
    assert!(s.focus_key(VK_SPACE.0, ArrowMods::default(), false));
    assert!(s.markup.doc.frame().is_some() && s.markup.flyout.is_none());
    assert!(s.focus_key(VK_RETURN.0, ArrowMods::default(), false));
    let ids: Vec<_> = s
        .markup
        .flyout
        .as_ref()
        .unwrap()
        .controls
        .iter()
        .map(|c| c.id)
        .collect();
    assert!(ids.contains(&ControlId::FrameItem(FrameItem::Reset)));
    for id in ids {
        assert_eq!(s.flyout_focus, Some(id));
        assert!(s.focus_key(VK_TAB.0, ArrowMods::default(), false));
    }
    assert_eq!(
        s.flyout_focus,
        Some(ControlId::FrameItem(FrameItem::Toggle))
    );
    assert!(s.focus_key(VK_SPACE.0, ArrowMods::default(), false));
    assert!(s.markup.doc.frame().is_none());
    s.key(EditorKey::Escape);
    assert!(s.markup.flyout.is_none());
}

fn drag(s: &mut State) -> Point {
    let point = |x, y| {
        let p = s.view().point(PointF { x, y });
        Point {
            x: p.x.floor() as i32,
            y: p.y.floor() as i32,
        }
    };
    let from = point(78., 38.);
    let to = point(125., 90.);
    s.left_down(from, Mods::default());
    s.mouse_move(to, Mods::default(), MK_LBUTTON);
    to
}

#[test]
fn history_during_a_light_preserves_the_redaction_redo_and_copy() {
    for key in [EditorKey::Undo, EditorKey::Redo] {
        let e = editor();
        let mut s = e.state.borrow_mut();
        let redaction = snip_draw::Object::Redaction(snip_draw::Redaction {
            rect: RectF {
                left: 64.,
                top: 20.,
                right: 170.,
                bottom: 100.,
            },
        });
        s.markup.doc.add(redaction.clone());
        s.markup.doc.add(redaction);
        assert!(s.markup.doc.undo());
        let revision = s.markup.doc.revision();
        s.toggle_spot();
        let to = drag(&mut s);
        assert!(s.dragging_light() && s.pressing);
        s.auto.note(Effect::Changed);
        assert!(s.auto.settle(true, false));
        let auto = s.auto;
        s.key(key);
        assert_eq!(s.markup.doc.revision(), revision);
        assert!(s.spotting());
        assert!(!s.dragging_light() && !s.pressing);
        s.left_up(to, Mods::default());
        assert_eq!(s.markup.doc.revision(), revision);
        assert!(s.markup.doc.can_redo());
        assert_eq!(s.auto, auto);
        assert!(!s.auto.settle(true, false) && !s.auto.wanted());
        let pixels = s.output_pixels().unwrap();
        let at = (40 * 256 + 98) * 4;
        assert_eq!(&pixels.bgra[at..at + 4], &[0, 0, 0, 255]);
    }
}

fn keyboard_drag(s: &mut State) {
    s.flyout_focus = Some(ControlId::SpotItem(if s.markup.doc.spotlight().is_some() {
        SpotItem::Clear
    } else {
        SpotItem::Blur
    }));
    for key in [VK_TAB, VK_SPACE, VK_RIGHT, VK_DOWN] {
        assert!(s.focus_key(key.0, ArrowMods::default(), false));
    }
    assert!(s.dragging_light());
}

#[test]
fn keyboard_placement_does_not_intercept_a_toolbar_undo() {
    let e = editor();
    let mut s = e.state.borrow_mut();
    s.toggle_spot();
    let to = drag(&mut s);
    s.left_up(to, Mods::default());
    let revision = s.markup.doc.revision();
    keyboard_drag(&mut s);
    let undo = s
        .markup
        .shown_toolbar()
        .unwrap()
        .controls
        .iter()
        .find(|c| c.id == ControlId::Undo)
        .unwrap()
        .rect;
    let p = Point {
        x: (undo.left + undo.right) / 2,
        y: (undo.top + undo.bottom) / 2,
    };
    s.left_down(p, Mods::default());
    s.left_up(p, Mods::default());
    assert!(!s.markup.pressed() && !s.pressing && !s.dragging_light());
    assert!(s.spotting());
    assert_eq!(s.markup.doc.revision(), revision);
}

#[test]
fn shortcut_reselects_the_tool_under_spotlight() {
    for key in [EditorKey::Blur, EditorKey::Select] {
        let e = editor();
        let mut s = e.state.borrow_mut();
        s.key(key);
        s.toggle_spot();
        s.row_focus = Some(ControlId::Spotlight);
        s.focus_flyout(None);
        s.key(key);
        assert!(s.row_focus.is_none() && s.flyout_focus.is_none());
        let button = if key == EditorKey::Blur {
            ControlId::Blur
        } else {
            ControlId::Select
        };
        assert!(
            s.markup
                .shown_toolbar()
                .unwrap()
                .controls
                .iter()
                .any(|c| c.id == button && c.state == ControlState::Checked)
        );
        let to = drag(&mut s);
        s.left_up(to, Mods::default());
        assert!(s.markup.doc.spotlight().is_none());
        assert!(!s.spotting());
        if key == EditorKey::Blur {
            assert!(
                s.markup
                    .doc
                    .objects()
                    .any(|(_, o)| matches!(o, snip_draw::Object::Blur(_)))
            );
        }
        s.toggle_spot();
        let to = drag(&mut s);
        assert!(s.dragging_light());
        s.key(key);
        s.left_up(to, Mods::default());
        assert!(!s.pressing && !s.dragging_light() && !s.spotting());
        assert!(s.markup.doc.spotlight().is_none());
    }
}

#[test]
fn dismissed_keyboard_light_cannot_reach_output() {
    for menu in [true, false] {
        let e = editor();
        let mut s = e.state.borrow_mut();
        s.toggle_spot();
        if menu {
            let to = drag(&mut s);
            s.left_up(to, Mods::default());
            assert!(s.markup.doc.spotlight().is_some());
        }
        let lights = s.markup.doc.spotlight().cloned();
        keyboard_drag(&mut s);
        if menu {
            s.context_menu_by_key();
        } else {
            s.relayout();
        }
        assert!(!s.spotting() && !s.dragging_light());
        s.key(EditorKey::Escape);
        s.finish_drag();
        assert_eq!(s.markup.doc.spotlight(), lights.as_ref());
    }
}

#[test]
fn interruption_clears_the_preview_and_its_input_owner() {
    let e = editor();
    let mut s = e.state.borrow_mut();
    for mouse in [false, true] {
        for msg in [
            WM_KILLFOCUS,
            WM_ACTIVATE,
            WM_CANCELMODE,
            WM_CAPTURECHANGED,
            WM_RBUTTONUP,
            WM_KEYDOWN,
        ] {
            if !s.spotting() {
                s.toggle_spot();
            }
            if mouse {
                drag(&mut s);
            } else {
                keyboard_drag(&mut s);
            }
            assert!(s.dragging_light());
            if msg == WM_KEYDOWN {
                s.key(EditorKey::Escape);
            } else {
                s.handle(msg, WPARAM(0), LPARAM(1));
            }
            assert!(
                !s.dragging_light() && !s.pressing,
                "mouse={mouse}, message={msg}"
            );
            let active = s.spot.as_ref().unwrap();
            assert!(active.current.is_none() && active.keyboard.is_none());
            s.finish_drag();
            assert!(s.markup.doc.spotlight().is_none());
        }
    }
}

#[test]
fn outputs_take_a_live_light_once_and_ignore_later_cancelled_previews() {
    let e = editor();
    let mut s = e.state.borrow_mut();
    s.toggle_spot();
    let to = drag(&mut s);
    s.key(EditorKey::Pin);
    assert!(matches!(s.requests.last(), Some(EditorRequest::Pin)));
    let revision = s.markup.doc.revision();
    s.left_up(to, Mods::default());
    let pixels = s.output_pixels().unwrap();
    let area = s.markup.doc.spotlight().unwrap().lights[0].rect;
    assert_eq!(area.size(), Size { w: 47, h: 52 });
    let corner = (area.left as u32, area.top as u32);
    assert_eq!(pixels.pixel(corner.0, corner.1), Some([0, 0, 102, 255]));
    assert_eq!(pixels.pixel(corner.0 + 4, corner.1), Some([0, 0, 255, 255]));
    assert_eq!(pixels.bgra[2], 102);
    assert_eq!(pixels.bgra[(40 * 256 + 98) * 4 + 2], 255);
    keyboard_drag(&mut s);
    let Some(row_copy::Source::Ready(held)) = s.held_picture() else {
        panic!()
    };
    assert_eq!(held.bgra, pixels.bgra);
    assert!(s.dragging_light());
    s.expand_frame();
    assert!(!s.dragging_light());
    s.finish_drag();
    assert_eq!(s.markup.doc.revision(), revision);
    // Both Copy variants and both Save commands share these inputs.
    let copy = s.copy_input(None).unwrap().bitmap().unwrap();
    let save = s.save_input(revision, false).unwrap().bitmap().unwrap();
    assert_eq!(copy.bgra, pixels.bgra);
    assert_eq!(save.bgra, pixels.bgra);
    drop(s);
    let pin = e.pin_source().unwrap().framed.unwrap().bitmap().unwrap();
    assert_eq!(pin.bgra, pixels.bgra);
}

#[test]
fn save_as_finishes_keyboard_placement_but_closing_cancels_it() {
    let e = editor();
    let mut s = e.state.borrow_mut();
    s.toggle_spot();
    keyboard_drag(&mut s);
    s.test_picker_cancelled = Some(false);
    s.click_toolbar(ControlId::SaveAs, false);
    assert_eq!(s.test_picker_cancelled, Some(true));
    assert!(s.markup.doc.spotlight().is_some());
    let revision = s.markup.doc.revision();
    s.toggle_spot();
    keyboard_drag(&mut s);
    s.close_asked(false);
    assert!(s.asking() && !s.dragging_light() && !s.spotting());
    s.finish_drag();
    assert_eq!(s.markup.doc.revision(), revision);
}

#[test]
fn share_finishes_a_live_light_like_copy() {
    let e = editor();
    let mut s = e.state.borrow_mut();
    s.toggle_spot();
    keyboard_drag(&mut s);
    s.click_toolbar(ControlId::Share, false);
    assert!(s.markup.doc.spotlight().is_some());
    assert!(!s.dragging_light() && !s.spotting());
    assert!(s.requests.contains(&EditorRequest::Share));
}

#[test]
fn scan_text_keeps_its_source_and_cancels_the_light() {
    let e = editor();
    let mut s = e.state.borrow_mut();
    s.markup.set_text_tools(text_tools_for(true));
    s.text = TextActions::with_submit(true, |job, _, _, _| {
        assert_eq!(job.picture.bgra[2], 255);
        assert!(job.crop.is_none());
        true
    });
    let sink = s.text_sink();
    let picture = s.picture.clone();
    s.text.start_shared(picture, None, &sink).unwrap();
    s.scan.part = Some(s.full());
    s.toggle_spot();
    keyboard_drag(&mut s);
    s.click_toolbar(ControlId::ScanText, false);
    assert!(s.markup.scan_text_on());
    assert!(!s.spotting() && !s.dragging_light());
    s.finish_drag();
    assert!(s.markup.doc.spotlight().is_none());
}
