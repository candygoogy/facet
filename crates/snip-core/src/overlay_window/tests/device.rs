//! One graphics device for the overlay and the editors (review D).

use super::*;

/// A hidden overlay and a hidden editor on one renderer, as Core makes them.
fn sharing_one_renderer() -> (Rc<Renderer>, Overlay, Layout, crate::Editor) {
    snip_win::set_dpi_awareness().unwrap();
    let renderer = Rc::new(Renderer::new(Backend::Hardware).unwrap());
    let layout = Layout::new(vec![Monitor {
        id: MonitorId(1),
        bounds: rect(0, 0, 640, 360),
        scale_percent: 100,
        hdr: false,
    }])
    .unwrap();
    let overlay = Overlay::prepare_on(&layout, Rc::clone(&renderer)).unwrap();
    hide_from_the_desktop(&mut overlay.state.borrow_mut(), false);
    let editor = shared_editor(&renderer);
    (renderer, overlay, layout, editor)
}

fn shared_editor(renderer: &Rc<Renderer>) -> crate::Editor {
    crate::Editor::open_with(
        std::sync::Arc::new(snip_geometry::Bitmap::new(Size { w: 200, h: 100 })),
        None,
        crate::EditorOptions {
            show: false,
            auto_copy: false,
            renderer: Some(Rc::clone(renderer)),
            ..crate::EditorOptions::default()
        },
    )
    .unwrap()
}

/// The overlay shows over a frozen screen made on the device in use and paints it
/// without breaking (a paint on a lost device would close it).
fn shows_and_paints(overlay: &mut Overlay, layout: &Layout) {
    let frozen = grey_frozen(overlay, layout);
    let before = paints(overlay);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, true)
        .unwrap();
    settle_frames(overlay);
    assert!(paints(overlay) > before, "the overlay painted");
    assert!(overlay.is_open(), "and stayed open");
    overlay.state.borrow_mut().close();
    settle_frames(overlay);
}

#[test]
fn editors_on_cores_renderer_make_no_graphics_device() {
    let (renderer, _overlay, _layout, first) = sharing_one_renderer();
    let made = Renderer::devices_made();
    let second = shared_editor(&renderer);
    assert_eq!(Renderer::devices_made(), made, "an editor made a device");
    assert!(first.read_back().is_some() && second.read_back().is_some());
}

#[test]
fn a_lost_shared_device_is_made_again_once_and_every_window_follows() {
    let (renderer, mut overlay, layout, editor) = sharing_one_renderer();
    shows_and_paints(&mut overlay, &layout);
    let made = Renderer::devices_made();

    // The overlay sees the reset first (its device before a freeze).
    renderer.simulate_device_lost();
    overlay.device().unwrap();
    assert_eq!(Renderer::devices_made(), made + 1);
    assert_eq!(renderer.generation(), 1);
    assert!(
        editor.read_back().is_none(),
        "the editor's swap chain is on the lost device"
    );
    editor.follow_device();
    assert_eq!(Renderer::devices_made(), made + 1, "the editor made none");
    assert!(
        editor.read_back().is_some(),
        "the editor paints on the new device"
    );
    shows_and_paints(&mut overlay, &layout);

    // An editor sees it first: the overlay's windows are made again on its device.
    renderer.simulate_device_lost();
    editor.follow_device();
    assert_eq!(Renderer::devices_made(), made + 2);
    assert!(editor.read_back().is_some());
    assert_ne!(overlay.state.borrow().built_on, renderer.generation());
    shows_and_paints(&mut overlay, &layout);
    assert_eq!(overlay.state.borrow().built_on, renderer.generation());
    assert_eq!(Renderer::devices_made(), made + 2, "the overlay made none");
}
