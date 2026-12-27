//! How far something is: WinUI's ProgressBar, a 3 px fill over a 1 px track.

use std::time::Duration;

use gpui::{
    App, ElementId, InteractiveElement as _, IntoElement, ParentElement as _, RenderOnce, Role,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div, px, relative,
};

use crate::theme::palette;
use crate::widgets::motion::{Transition, transition};

/// How long the fill takes to reach a new value, evenly.
const FILL: Duration = Duration::from_millis(200);

/// A progress line as wide as what holds it.
#[derive(IntoElement)]
pub struct ProgressLine {
    id: ElementId,
    label: SharedString,
    value: f32,
}

impl ProgressLine {
    /// `value` (0 to 1) of what `label` names to screen readers.
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>, value: f32) -> Self {
        ProgressLine {
            id: id.into(),
            label: label.into(),
            value: value.clamp(0.0, 1.0),
        }
    }
}

impl RenderOnce for ProgressLine {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = palette(cx);
        let shown = transition(
            self.id.clone(),
            self.value,
            Transition::new(FILL),
            window,
            cx,
        );
        div()
            .id(self.id)
            .relative()
            .w_full()
            .h(px(3.0))
            .role(Role::ProgressIndicator)
            .aria_label(self.label)
            .aria_min_numeric_value(0.0)
            .aria_max_numeric_value(100.0)
            .aria_numeric_value(f64::from((self.value * 100.0).round()))
            .child(
                div()
                    .absolute()
                    .top(px(1.0))
                    .left_0()
                    .right_0()
                    .h(px(1.0))
                    .rounded(px(1.0))
                    .bg(p.strong_fill),
            )
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .h_full()
                    .w(relative(shown))
                    .rounded(px(1.5))
                    .bg(p.accent),
            )
    }
}
