//! Thin accessibility wrapper for GPUI elements, exposing AccessKit properties
//! (`disabled`, `live`) that GPUI's `StatefulInteractiveElement` does not set directly.

use std::panic::Location;

use gpui::{
    A11ySubtreeBuilder, App, Bounds, Element, ElementId, GlobalElementId, InspectorElementId,
    IntoElement, LayoutId, Pixels, StyleRefinement, Styled, Window, accesskit,
};

/// Wraps a GPUI [`Element`] transparently while writing extra AccessKit node properties
/// (`disabled`, `live`) in [`Element::write_a11y_info`].
pub struct A11yNode<E> {
    inner: E,
    disabled: bool,
    live: Option<accesskit::Live>,
}

impl<E> A11yNode<E> {
    /// Marks the node as disabled (`IsEnabled = false` in UIA) when `disabled` is true.
    pub fn a11y_disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Sets the AccessKit live-region politeness (`UIA_LiveRegionChangedEventId`).
    pub fn a11y_live(mut self, live: accesskit::Live) -> Self {
        self.live = Some(live);
        self
    }

    /// Conditionally sets the AccessKit live-region politeness.
    pub fn a11y_live_if(mut self, live: Option<accesskit::Live>) -> Self {
        self.live = live;
        self
    }
}

impl<E: Styled> Styled for A11yNode<E> {
    fn style(&mut self) -> &mut StyleRefinement {
        self.inner.style()
    }
}

impl<E: Element> Element for A11yNode<E> {
    type RequestLayoutState = E::RequestLayoutState;
    type PrepaintState = E::PrepaintState;

    fn id(&self) -> Option<ElementId> {
        self.inner.id()
    }

    fn source_location(&self) -> Option<&'static Location<'static>> {
        self.inner.source_location()
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        self.inner.request_layout(id, inspector_id, window, cx)
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.inner
            .prepaint(id, inspector_id, bounds, request_layout, window, cx)
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.inner.paint(
            id,
            inspector_id,
            bounds,
            request_layout,
            prepaint,
            window,
            cx,
        );
    }

    fn a11y_role(&self) -> Option<accesskit::Role> {
        self.inner.a11y_role()
    }

    fn write_a11y_info(&self, node: &mut accesskit::Node) {
        self.inner.write_a11y_info(node);
        if self.disabled {
            node.set_disabled();
        }
        if let Some(live) = self.live {
            node.set_live(live);
        }
    }

    fn a11y_synthetic_children(
        &mut self,
        prepaint: &mut Self::PrepaintState,
        builder: &mut A11ySubtreeBuilder,
    ) {
        self.inner.a11y_synthetic_children(prepaint, builder);
    }
}

/// Extension methods for attaching `disabled` and `live` AccessKit properties to any GPUI element.
pub trait A11yExt: IntoElement + Sized {
    /// Marks this element as disabled in the accessibility tree when `disabled` is true.
    fn a11y_disabled(self, disabled: bool) -> A11yNode<Self::Element> {
        A11yNode {
            inner: self.into_element(),
            disabled,
            live: None,
        }
    }

    /// Marks this element as a live region with the given AccessKit politeness level.
    fn a11y_live(self, live: accesskit::Live) -> A11yNode<Self::Element> {
        A11yNode {
            inner: self.into_element(),
            disabled: false,
            live: Some(live),
        }
    }

    /// Conditionally marks this element as a live region.
    fn a11y_live_if(self, live: Option<accesskit::Live>) -> A11yNode<Self::Element> {
        A11yNode {
            inner: self.into_element(),
            disabled: false,
            live,
        }
    }
}

impl<T: IntoElement> A11yExt for T {}

/// Inspects the AccessKit node that GPUI would emit for `el`.
/// Returns `None` if `el` lacks an `id()` or an `a11y_role()`, matching GPUI's prepaint gate.
#[cfg(test)]
pub(crate) fn inspect_node<E: Element>(el: &E) -> Option<accesskit::Node> {
    el.id()?;
    let role = el.a11y_role()?;
    let mut node = accesskit::Node::new(role);
    el.write_a11y_info(&mut node);
    Some(node)
}

/// Runs `f` inside a real GPUI `Render::render` pass so widgets using `window.use_keyed_state`
/// can be constructed and inspected safely in unit tests.
#[cfg(test)]
#[allow(clippy::expect_used)]
pub(crate) fn capture_in_render<T: 'static>(
    cx: &mut gpui::TestAppContext,
    f: impl Fn(&mut Window, &mut App) -> T + 'static,
) -> T {
    use std::cell::RefCell;
    use std::rc::Rc;

    struct Probe<F, T> {
        f: F,
        out: Rc<RefCell<Option<T>>>,
    }

    impl<F, T> gpui::Render for Probe<F, T>
    where
        F: Fn(&mut Window, &mut App) -> T + 'static,
        T: 'static,
    {
        fn render(
            &mut self,
            window: &mut Window,
            cx: &mut gpui::Context<Self>,
        ) -> impl IntoElement {
            *self.out.borrow_mut() = Some((self.f)(window, cx));
            gpui::div()
        }
    }

    let out = Rc::new(RefCell::new(None));
    let out_view = Rc::clone(&out);
    let (_, vcx) = cx.add_window_view(move |_, _| Probe { f, out: out_view });
    crate::widgets::draw(vcx);
    out.borrow_mut()
        .take()
        .expect("probe view rendered during draw")
}

/// WCAG 2.1 contrast ratio of `fg` composited over opaque `bg`.
#[cfg(test)]
pub(crate) fn contrast_ratio(fg: gpui::Hsla, bg: gpui::Rgba) -> f32 {
    let fg = gpui::Rgba::from(fg);
    let over = |f: f32, b: f32| f * fg.a + b * (1.0 - fg.a);
    let lum = |r: f32, g: f32, b: f32| {
        let lin = |c: f32| {
            if c <= 0.039_28 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
    };
    let l1 = lum(over(fg.r, bg.r), over(fg.g, bg.g), over(fg.b, bg.b));
    let l2 = lum(bg.r, bg.g, bg.b);
    (l1.max(l2) + 0.05) / (l1.min(l2) + 0.05)
}

/// All four stock Windows 11 Contrast Themes (Aquatic, Desert, Dusk, Night sky).
#[cfg(test)]
pub(crate) fn windows_contrast_themes() -> [(&'static str, snip_win::HighContrastColors); 4] {
    use snip_win::HighContrastColors;
    [
        (
            "Aquatic",
            HighContrastColors {
                window: [0x20, 0x20, 0x20],
                window_text: [0xFF, 0xFF, 0xFF],
                highlight: [0x8E, 0xE3, 0xF0],
                highlight_text: [0x26, 0x3B, 0x50],
                gray_text: [0xA6, 0xA6, 0xA6],
                hotlight: [0x75, 0xE9, 0xFC],
                btn_face: [0x20, 0x20, 0x20],
                btn_text: [0xFF, 0xFF, 0xFF],
                face_3d: [0x20, 0x20, 0x20],
            },
        ),
        (
            "Desert",
            HighContrastColors {
                window: [0xFF, 0xFA, 0xEF],
                window_text: [0x3D, 0x3D, 0x3D],
                highlight: [0x90, 0x39, 0x09],
                highlight_text: [0xFF, 0xF5, 0xE3],
                gray_text: [0x67, 0x67, 0x67],
                hotlight: [0x1C, 0x5E, 0x75],
                btn_face: [0xFF, 0xFA, 0xEF],
                btn_text: [0x20, 0x20, 0x20],
                face_3d: [0xFF, 0xFA, 0xEF],
            },
        ),
        (
            "Dusk",
            HighContrastColors {
                window: [0x2D, 0x32, 0x36],
                window_text: [0xFF, 0xFF, 0xFF],
                highlight: [0xA1, 0xBF, 0xDE],
                highlight_text: [0x21, 0x2D, 0x3B],
                gray_text: [0xA6, 0xA6, 0xA6],
                hotlight: [0x70, 0xEB, 0xDE],
                btn_face: [0x2D, 0x32, 0x36],
                btn_text: [0xB6, 0xF6, 0xF0],
                face_3d: [0x2D, 0x32, 0x36],
            },
        ),
        (
            "Night sky",
            HighContrastColors {
                window: [0x00, 0x00, 0x00],
                window_text: [0xFF, 0xFF, 0xFF],
                highlight: [0xD6, 0xB4, 0xFD],
                highlight_text: [0x2B, 0x2B, 0x2B],
                gray_text: [0xA6, 0xA6, 0xA6],
                hotlight: [0x80, 0x80, 0xFF],
                btn_face: [0x00, 0x00, 0x00],
                btn_text: [0xFF, 0xFF, 0xFF],
                face_3d: [0x00, 0x00, 0x00],
            },
        ),
    ]
}
