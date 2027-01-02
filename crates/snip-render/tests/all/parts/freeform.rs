use super::*;

#[test]
fn a_freeform_blur_follows_the_path_even_when_its_bounds_stay_put() {
    let scene = Scene::new();
    let backdrop = Backdrop::new(0.6);
    let mut target = scene.renderer.offscreen(MONITOR.size()).unwrap();
    let start = Frame::new(Mode::Freeform, Vec::new()).draw(Object::Blur(snip_draw::Blur {
        rect: rect(400, 300, 520, 450).into(),
        look: snip_draw::BlurLook::Blur,
        strength: 5,
    }));
    let mut before = None;
    let mut previous = None;
    for x in [340, 400, 340] {
        let frame = start.clone().pointer(&[
            Pointer::Down(at(300, 200)),
            Pointer::Move(at(600, 200)),
            Pointer::Move(at(600, 500)),
            Pointer::Move(at(x, 500)),
            Pointer::Move(at(x, 250)),
            Pointer::Up(at(300, 250)),
        ]);
        let mut p = target.begin().unwrap();
        let motion = frame.motion();
        let view = frame.view(&backdrop, &motion);
        paint_underlay(&mut p, &scene.image, &view);
        p.finish().unwrap();
        let preview = target.read_back().unwrap().pixel(401, 350);
        assert_ne!(before, preview);
        let out = frame.selection.region().unwrap();
        let flat = snip_render::flatten(
            &scene.renderer,
            &pattern(),
            &frame.doc,
            Point::default(),
            out,
        )
        .unwrap();
        assert_eq!(preview, flat.pixel(101, 150));
        let now = underlay_footprint(&view);
        assert_ne!(
            underlay_changed_parts(previous.as_ref(), &now),
            Changed::Parts(vec![])
        );
        previous = Some(now);
        before = preview;
    }
}
