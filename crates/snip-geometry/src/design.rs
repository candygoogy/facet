//! The design numbers Facet's two drawing stacks share: the Direct2D renderer (the overlay's menus,
//! the tray menu) and the GPUI windows (Home, Settings, Welcome) read them from here, so one kind
//! of thing has one design. Sizes are in DIPs, times in milliseconds.

/// One menu family: the overlay's geometry, used by the tray menu and the windows' menus.
pub mod menu {
    /// The surface's corners.
    pub const RADIUS: f32 = 8.0;
    /// Padding inside the surface, around its rows.
    pub const PAD: f32 = 4.0;
    /// A row's height.
    pub const ROW: f32 = 36.0;
    /// Space between two rows.
    pub const ROW_GAP: f32 = 2.0;
    /// A row's corners.
    pub const ROW_RADIUS: f32 = 4.0;
    /// The box a row's 16-DIP icon is centred in, from its left edge.
    pub const ICON: (f32, f32) = (12.0, 28.0);
    /// Where a row's label starts with an icon before it.
    pub const LABEL: f32 = 40.0;
    /// Where a row's label starts without an icon.
    pub const LABEL_BARE: f32 = 12.0;
    /// A row's right inset (its keys, its switch).
    pub const RIGHT: f32 = 12.0;
    /// Space above and below a separator (1 DIP, edge to edge).
    pub const SEPARATOR_GAP: f32 = 4.0;
    /// The chosen row's accent bar: width, height, corners.
    pub const BAR: (f32, f32, f32) = (3.0, 16.0, 1.5);
    /// A command menu's width (the tray, New's options).
    pub const COMMAND_WIDTH: f32 = 292.0;
    /// The "…" menu's width.
    pub const MORE_WIDTH: f32 = 240.0;
    /// A right-click menu's width: room for its keys after the longest label.
    pub const CONTEXT_WIDTH: f32 = 216.0;
    /// The narrowest a drop-down list gets (it takes its field's width otherwise).
    pub const LIST_MIN_WIDTH: f32 = 168.0;
    /// How far a command menu slides in from its button.
    pub const SLIDE: f32 = 8.0;
    /// The dark surface's 1 px edge, as RGBA: the overlay's flyout edge, which sets a dark
    /// menu apart from the dark windows under it. The surface itself is acrylic's resting
    /// #2c2c2c in both stacks.
    pub const EDGE_DARK: [u8; 4] = [0x75, 0x75, 0x75, 0x66];
    /// The tray menu's header: its height, and its app icon.
    pub const HEADER: f32 = 52.0;
    /// See [`HEADER`].
    pub const HEADER_ICON: f32 = 32.0;
}

/// Keycaps: flat keys with a lip, never buttons (decision 8), in three sizes.
pub mod keycap {
    /// One size of keycap.
    #[derive(Debug, Clone, Copy, PartialEq)]
    pub struct Cap {
        /// Its height.
        pub height: f32,
        /// Its least width.
        pub min_width: f32,
        /// Padding at each side of its text.
        pub pad: f32,
        /// Its corners.
        pub radius: f32,
        /// Its text size (semibold).
        pub text: f32,
        /// The lip under it.
        pub lip: f32,
    }

    /// In menus (the tray, New's options): 22 high, 11 px.
    pub const SMALL: Cap = Cap {
        height: 22.0,
        min_width: 22.0,
        pad: 6.0,
        radius: 4.0,
        text: 11.0,
        lip: 1.5,
    };
    /// In rows and on Home: 26 high, 12 px.
    pub const MEDIUM: Cap = Cap {
        height: 26.0,
        min_width: 28.0,
        pad: 8.0,
        radius: 6.0,
        text: 12.0,
        lip: 2.0,
    };
    /// On a summary card: 40 high, 15 px.
    pub const LARGE: Cap = Cap {
        height: 40.0,
        min_width: 44.0,
        pad: 13.0,
        radius: 8.0,
        text: 15.0,
        lip: 3.0,
    };
    /// Space between two caps.
    pub const GAP: f32 = 4.0;

    /// A keycap's colours, as RGBA: its fill, its 1 px edge, the lip inside its bottom, its
    /// text.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct Colours {
        /// The fill.
        pub fill: [u8; 4],
        /// The 1 px edge.
        pub edge: [u8; 4],
        /// The lip.
        pub lip: [u8; 4],
        /// The text.
        pub text: [u8; 4],
    }

    /// Light mode: white at 80 %, black edges at 12 %, a 20 % lip, text at 80 %.
    pub const LIGHT: Colours = Colours {
        fill: [0xff, 0xff, 0xff, 0xcc],
        edge: [0x00, 0x00, 0x00, 0x1f],
        lip: [0x00, 0x00, 0x00, 0x33],
        text: [0x00, 0x00, 0x00, 0xcc],
    };
    /// Dark mode: white at 7.5 %, white edges at 10 %, a black 50 % lip, text at 88 %.
    pub const DARK: Colours = Colours {
        fill: [0xff, 0xff, 0xff, 0x13],
        edge: [0xff, 0xff, 0xff, 0x1a],
        lip: [0x00, 0x00, 0x00, 0x80],
        text: [0xff, 0xff, 0xff, 0xe0],
    };
    /// How strong the caps are while the shortcuts are paused.
    pub const PAUSED: f32 = 0.4;
}

/// One motion table (decision 9): Windows' and Snipping Tool's timings, as the renderer has
/// them, on WinUI's curves.
pub mod motion {
    /// Fluent's "faster": a hover's fill fading out, a cross-fade of a line of text.
    pub const FASTER_MS: u64 = 83;
    /// How long the fade of something that also moves takes, linear, either way (Windows 11:
    /// a flyout, a menu, a bar, a toast fading while it slides, reveals or grows). What only
    /// fades (a tooltip, a hint, a chip) keeps [`FAST_MS`]. One line to take back to
    /// [`FAST_MS`].
    pub const MOVING_FADE_MS: u64 = FASTER_MS;
    /// Fluent's "fast": a command menu (the tray, New's options, "…") opening, any menu
    /// closing, a switch's knob, keycaps dimming, a fold.
    pub const FAST_MS: u64 = 167;
    /// A list revealed from its chosen row outwards, as the overlay's mode menu.
    pub const LIST_MS: u64 = 204;
    /// Fluent's "normal": something that moves or changes size (a field growing to its
    /// label, a block moving, a page light cross-fading).
    pub const NORMAL_MS: u64 = 250;
    /// How long a folding block takes to close, a little quicker than it opens.
    pub const FOLD_CLOSE_MS: u64 = 200;
    /// The one looping pulse (the recording dot, the listening dot): opacity from 1 down to
    /// [`PULSE_LOW`] and back over this, easing in and out.
    pub const PULSE_MS: u64 = 1_600;
    /// The pulse's faintest opacity.
    pub const PULSE_LOW: f32 = 0.45;
    /// The spring a mark flies on when its target can change mid-flight (the line over the
    /// window under the pointer): critically damped, this natural frequency per second.
    /// 95 % of the way in 85 ms, within a pixel of a 1000-pixel jump in 180 ms. At 120 the flight
    /// read as a jump on a 240 Hz screen, and 60 was still a little quick.
    pub const SPRING_PER_S: f32 = 48.0;
    /// How far a drop-down's chevron dips while its button is pressed, in DIPs (WinUI's
    /// DropDownButton and ComboBox chevron): down over [`FASTER_MS`], back over [`FAST_MS`],
    /// on [`DECELERATE`] both ways. The same on the bars, the flyouts and the windows.
    pub const CHEVRON_DIP: f32 = 2.0;
    /// How far past its place something that slides in aims, in DIPs, stopping in place as
    /// it gets there (the bars, the toast and the corner card): it lands sooner, on a step
    /// of whole pixels no further apart than the ones before, instead of a lone last pixel
    /// late on the curve's tail.
    pub const LAND_DIP: f32 = 5.0;
    /// How far a page or view that comes in rises into place, in DIPs (a page change in
    /// Settings, the turn between Home and Settings), the same as a menu's slide.
    pub const PAGE_RISE_DIP: f32 = 8.0;
    /// How long that rise takes, on [`OPEN`]; the two views cross-fade meanwhile over
    /// [`FASTER_MS`].
    pub const PAGE_RISE_MS: u64 = 200;
    /// The navigation's accent pill: its leading end moves over this as it goes to another
    /// item...
    pub const PILL_LEAD_MS: u64 = 200;
    /// ...and its trailing end over this, so it stretches the way it goes.
    pub const PILL_TRAIL_MS: u64 = 300;
    /// Fluent's decelerate curve (`cubic-bezier(0, 0, 0, 1)`), for what enters or opens.
    pub const DECELERATE: [f32; 4] = [0.0, 0.0, 0.0, 1.0];
    /// Fluent's accelerate curve (`cubic-bezier(0.7, 0, 1, 0.5)`), for what leaves or
    /// closes.
    pub const ACCELERATE: [f32; 4] = [0.7, 0.0, 1.0, 0.5];
    /// Gentle start, soft landing (`cubic-bezier(0.2, 0, 0.1, 1)`): folds, pages, gliding
    /// selection and bar morphs.
    pub const OPEN: [f32; 4] = [0.2, 0.0, 0.1, 1.0];
    /// Even ease in and out (`cubic-bezier(0.33, 0, 0.67, 1)`): heights or positions closing
    /// or moving with layout.
    pub const MOVE: [f32; 4] = [0.33, 0.0, 0.67, 1.0];
    /// Snipping Tool's list revealed from its chosen row (`cubic-bezier(0, 0.48, 0, 0.86)`):
    /// the overlay's mode menu and the windows' drop-down lists, over [`LIST_MS`].
    pub const LIST_REVEAL: [f32; 4] = [0.0, 0.48, 0.0, 0.86];
    /// Windows 11's point-to-point curve (`cubic-bezier(0.55, 0.55, 0, 1)`): under way at
    /// once, then settling softly, for something that moves from one place to another.
    pub const POINT: [f32; 4] = [0.55, 0.55, 0.0, 1.0];
    /// Purpose alias: what glides in place (a bar changing shape, a segment's or a switch
    /// row's thumb, the navigation's pill, a slot sliding over), over the same durations as
    /// before. One line to take back to [`OPEN`].
    pub const GLIDE: [f32; 4] = POINT;
    /// Purpose alias for [`DECELERATE`]: menus and toasts appearing.
    pub const APPEAR: [f32; 4] = DECELERATE;
    /// Purpose alias for [`ACCELERATE`]: slides and reveals leaving.
    pub const LEAVE: [f32; 4] = ACCELERATE;
}

#[cfg(test)]
mod tests {
    use super::motion;

    #[test]
    fn shared_motion_vocabulary_matches_design_table() {
        assert_eq!(motion::FOLD_CLOSE_MS, 200);
        assert_eq!(motion::OPEN, [0.2, 0.0, 0.1, 1.0]);
        assert_eq!(motion::MOVE, [0.33, 0.0, 0.67, 1.0]);
        assert_eq!(motion::APPEAR, motion::DECELERATE);
        assert_eq!(motion::LEAVE, motion::ACCELERATE);
        assert_eq!(motion::POINT, [0.55, 0.55, 0.0, 1.0]);
        assert_eq!(motion::GLIDE, motion::POINT);
        assert_eq!(motion::MOVING_FADE_MS, 83);
        for curve in [
            motion::DECELERATE,
            motion::ACCELERATE,
            motion::OPEN,
            motion::MOVE,
            motion::POINT,
            motion::APPEAR,
            motion::LEAVE,
        ] {
            assert!(
                (0.0..=1.0).contains(&curve[0]),
                "x1 out of range: {curve:?}"
            );
            assert!(
                (0.0..=1.0).contains(&curve[2]),
                "x2 out of range: {curve:?}"
            );
        }
    }
}
