//! Controls of snip-ui's own, beside gpui-component's, drawn with the design tokens of
//! [`crate::theme::Palette`]. Every window builds its pages
//! from these, so one kind of thing has one design:
//!
//! - [`card`]: [`card::SettingsCard`] (one setting's row), [`card::CardGroup`] (rows joined,
//!   dependent ones indented), [`card::section_header`], [`card::SummaryCard`] (a page's
//!   lead card, lit by its page's hue);
//! - [`controls`]: [`controls::Toggle`] (the tactile switch), [`controls::PushButton`]
//!   (standard, accent, subtle), [`controls::focus_ring`];
//! - [`icon`]: Segoe Fluent Icons' [`icon::glyph`]s, the navigation's colour
//!   [`icon::NavTile`]s and snip's [`icon::AppIcon`];
//! - [`nav`]: [`nav::NavItem`] and the sliding [`nav::NavPill`];
//! - [`keycaps`]: a shortcut as [`keycaps::Keycaps`] (settings, home, welcome), and the
//!   [`keycaps::ListeningField`] they turn into while a new one is pressed;
//! - [`drill`]: the drill in and out between Home and Settings, and the stagger of what comes;
//! - [`menu_button`]: [`menu_button::MenuButton`], the one way a menu opens (and comes down);
//! - [`motion`]: the one hover fade every control's fill follows, and
//!   [`motion::InlineReveal`] for a control that comes and goes in a row;
//! - [`smooth_scroll`]: [`smooth_scroll::SmoothScroll`], smooth mouse-wheel scrolling shared
//!   by every scroll container in snip-ui.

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
pub mod shortcut_recorder;
pub mod smooth_scroll;
pub mod tooltip;

// The home and welcome windows' own (polish part b).
pub mod info_bar;
pub mod scene;
pub mod segmented;
