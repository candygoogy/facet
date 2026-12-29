//! Controls of snip-ui's own, beside gpui-component's, drawn with the design tokens of
//! [`crate::theme::Palette`]. Every window builds its pages
//! from these, so one kind of thing has one design:
//!
//! - [`card`]: [`card::SettingsCard`] (one setting's row), [`card::CardGroup`] (rows joined,
//!   dependent ones indented), [`card::section_header`], [`card::SummaryCard`] (a page's
//!   lead card);
//! - [`controls`]: [`controls::Toggle`] (the tactile switch), [`controls::PushButton`]
//!   (standard, accent, subtle), [`controls::focus_ring`];
//! - [`icon`]: Segoe Fluent Icons' [`icon::glyph`]s and snip's [`icon::AppIcon`];
//! - [`nav`]: [`nav::NavItem`] and the two-phase stretching [`nav::NavPill`];
//! - [`scrollbar`]: [`scrollbar::ScrollBar`], WinUI 3's overlay panning-to-expanded scrollbar;
//! - [`keycaps`]: a shortcut as [`keycaps::Keycaps`] (settings, home, welcome), and the
//!   [`keycaps::ListeningField`] they turn into while a new one is pressed;
//! - [`drill`]: the drill in and out between Home and Settings, and the stagger of what comes;
//! - [`menu_button`]: [`menu_button::MenuButton`], the one way a menu opens (and comes down);
//! - [`motion`]: the one hover fade every control's fill follows, and
//!   [`motion::InlineReveal`] for a control that comes and goes in a row;
//! - [`smooth_scroll`]: [`smooth_scroll::SmoothScroll`], smooth mouse-wheel scrolling shared
//!   by every scroll container in snip-ui.

pub mod a11y;
pub mod card;
pub mod controls;
pub mod dial;
pub mod drill;
pub mod facet_menu;
pub mod icon;
pub mod keycaps;
pub mod menu_button;
pub mod motion;
pub mod nav;
pub mod progress;
pub mod scrollbar;
pub mod shortcut_recorder;
pub mod smooth_scroll;
pub mod title_bar;
pub mod tooltip;

// Home and Welcome widgets.
pub mod info_bar;
pub mod scene;
pub mod segmented;

use gpui::SharedString;

/// Deferred test selector carried by widgets so release builds never format selector
/// strings (`debug_selector` skips its closure in release).
#[derive(Clone)]
pub(crate) enum DebugSelector {
    /// An already-built selector string.
    Text(SharedString),
    /// `prefix` + `body` (for example `"setting-"` + `"general.tray_icon"`).
    Prefixed(&'static str, &'static str),
    /// `prefix` + `body` + `suffix` (for example `"setting-"` + key + `".cancel"`).
    PrefixedSuffixed(&'static str, &'static str, &'static str),
}

impl DebugSelector {
    pub(crate) fn setting(key: &'static str) -> Self {
        Self::Prefixed("setting-", key)
    }

    pub(crate) fn setting_suffix(key: &'static str, suffix: &'static str) -> Self {
        Self::PrefixedSuffixed("setting-", key, suffix)
    }

    pub(crate) fn format(&self) -> String {
        self.format_with("")
    }

    pub(crate) fn format_with(&self, extra: &str) -> String {
        match self {
            Self::Text(s) => {
                if extra.is_empty() {
                    s.to_string()
                } else {
                    format!("{s}{extra}")
                }
            }
            Self::Prefixed(prefix, body) => format!("{prefix}{body}{extra}"),
            Self::PrefixedSuffixed(prefix, body, suffix) => {
                format!("{prefix}{body}{suffix}{extra}")
            }
        }
    }
}

/// Draws the test's window until nothing more waits to be done.
#[cfg(test)]
pub(crate) fn draw(cx: &mut gpui::VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
}
