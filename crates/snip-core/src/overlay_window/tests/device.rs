//! One graphics device for the overlay and the editors (review D).

use super::*;

#[test]
fn idle_trim_submits_even_a_zone_line_or_hint_on_its_own() {
    for layers in 0..16 {
        let changed = std::array::from_fn(|i| Ok(layers & (1 << i) != 0));
        let mut submitted = false;
        commit_idle_releases(changed, || {
            submitted = true;
            Ok(())
        });
        assert_eq!(submitted, layers != 0, "layer mask {layers:04b}");
    }
    // A failed layer must not strand another layer's successful release.
    let mut submitted = false;
    commit_idle_releases(
        [Err(failed("zone")), Ok(false), Ok(false), Ok(true)],
        || {
            submitted = true;
            Ok(())
        },
    );
    assert!(submitted);
}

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

/// How many references `device` has.
fn references(device: &ID3D11Device) -> u32 {
    use windows::core::{IUnknown, Interface};
    let raw = device.as_raw();
    // SAFETY: the raw pointer is `device`'s, alive for the whole call; the reference added is
    // given back at once.
    unsafe {
        let unknown = IUnknown::from_raw_borrowed(&raw).unwrap();
        (Interface::vtable(unknown).AddRef)(unknown.as_raw());
        (Interface::vtable(unknown).Release)(unknown.as_raw())
    }
}

/// An overlay that goes takes all it made on its graphics device with it, also after a
/// capture that read pixels back: nothing but the test still holds the device. Each overlay
/// that left something kept its whole device, 45 to 90 MB, until the process ended, and this
/// crate's tests, which make hundreds, reached 13 GB.
#[test]
fn an_overlay_that_goes_leaves_nothing_on_its_device() {
    let bounds = rect(0, 0, 1280, 720);
    for animations in [false, true] {
        let (mut overlay, layout) = hidden_overlay(bounds, animations);
        let device = overlay.device().unwrap();
        show_grey(&mut overlay, &layout, Mode::Rectangle, true);
        settle_frames(&mut overlay);
        pointer_drag(&overlay, at(200, 200), at(800, 600));
        settle_frames(&mut overlay);
        // The colour picker reads the screen back.
        for id in [ControlId::MoreTools, ControlId::ToolColorPicker] {
            let p = bar_point(&overlay, id);
            click_at(&mut overlay, p);
        }
        settle_frames(&mut overlay);
        assert!(references(&device) > 1);
        drop(overlay);
        // The compositor lets go a moment after the last commit.
        let end = Instant::now() + Duration::from_secs(5);
        while references(&device) > 1 && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(references(&device), 1, "animations {animations}");
    }
}
