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
    /// How long the fade of something that also moves takes, linear, either way (as Windows
    /// 11 fades a flyout, a command menu, a bar, a toast or a card that slides). What only
    /// fades (a tooltip, a hint, a chip, a list closing where it is) keeps [`FAST_MS`].
    pub const MOVING_FADE_MS: u64 = FASTER_MS;
    /// Fluent's "fast": a command menu (the tray, New's options, "…") opening, any menu
    /// closing, a switch's knob, keycaps dimming, a fold.
    pub const FAST_MS: u64 = 167;
    /// Popup travel and the single step of newly drawn selection dashes.
    pub const POPUP_MS: u64 = 367;
    /// Travel of a popup on Windows' TAS_SHOWPOPUP curve.
    pub const POPUP: [f32; 4] = [0.1, 0.9, 0.2, 1.0];
    /// A flyout aims half a slide past its resting place to land on whole pixels.
    pub const FLYOUT_LAND_DIP: f32 = 4.0;
    /// The capture dim follows Snipping Tool's measured entrance and exit.
    pub const DIM_IN_MS: u64 = 341;
    /// Slightly longer than the entrance.
    pub const DIM_OUT_MS: u64 = 350;
    /// The recording handoff keeps the morph, delayed reveal and handover in sync.
    pub const RECORD_MORPH_MS: u64 = 220;
    /// Delay before the recorder reveals its bar, allowing for the message in flight.
    pub const RECORD_REVEAL_MS: u32 = 195;
    /// Cross-fade to the live bar as the morph lands.
    pub const RECORD_HANDOVER_MS: u64 = 36;
    /// Measured Text extractor glow, also used by Scan text.
    pub const GLOW_TURN_DEG_PER_MS: f32 = 0.231;
    /// How long the glow fades over the result.
    pub const GLOW_FADE_MS: u64 = 150;
    /// When the glow reaches its widest stroke.
    pub const GLOW_WIDEST_MS: u64 = 97;
    /// When the stroke settles.
    pub const GLOW_SETTLED_MS: u64 = 290;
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

    /// How far the outline can reach when flying between peer zones.
    #[derive(Debug, Clone, Copy, PartialEq)]
    pub struct ZoneReach {
        /// Natural frequency of the leading edge, per second.
        pub front_per_s: f32,
        /// Natural frequency of the trailing edge, per second.
        pub back_per_s: f32,
        /// Extra width or height beyond the larger zone, in DIPs.
        pub cap_dip: f32,
    }

    /// The peer motion. A zero cap keeps the ordinary spring on every edge.
    pub const ZONE_REACH: ZoneReach = ZoneReach {
        front_per_s: 64.0,
        back_per_s: 44.0,
        cap_dip: 40.0,
    };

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
    /// Gentle start, soft landing (`cubic-bezier(0.2, 0, 0.1, 1)`): folds and pages.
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
    /// Purpose alias: what is on the screen and moves or changes size in place (a bar or a
    /// message changing shape, a segment's thumb, the navigation's pill, the record bar's
    /// slot, the editor's zoom, the delay dial), over the durations each has.
    pub const GLIDE: [f32; 4] = POINT;

    /// The cubic Bézier easing curve from (0, 0) to (1, 1) with control points (`x1`, `y1`) and
    /// (`x2`, `y2`), as CSS's `cubic-bezier()`: the eased value at time `t`. `x1` and `x2` must
    /// lie in 0..=1. `t` is clamped to 0..=1 (NaN counts as 0); 0 and 1 map exactly to 0 and 1.
    pub fn cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, t: f32) -> f32 {
        if t.is_nan() || t <= 0.0 {
            return 0.0;
        }
        if t >= 1.0 {
            return 1.0;
        }
        let x = Cubic::new(f64::from(x1), f64::from(x2));
        let y = Cubic::new(f64::from(y1), f64::from(y2));
        y.at(x.solve(f64::from(t))) as f32
    }

    /// One coordinate of the curve, `3(1-s)²s·p1 + 3(1-s)s²·p2 + s³`, as `((a·s + b)·s + c)·s`.
    #[derive(Debug)]
    pub struct Cubic {
        a: f64,
        b: f64,
        c: f64,
    }

    impl Cubic {
        /// The coordinate with inner control values `p1` and `p2`.
        pub fn new(p1: f64, p2: f64) -> Cubic {
            let c = 3.0 * p1;
            let b = 3.0 * (p2 - p1) - c;
            Cubic {
                a: 1.0 - c - b,
                b,
                c,
            }
        }

        /// The coordinate at parameter `s`.
        pub fn at(&self, s: f64) -> f64 {
            ((self.a * s + self.b) * s + self.c) * s
        }

        /// The derivative at parameter `s`.
        pub fn slope(&self, s: f64) -> f64 {
            (3.0 * self.a * s + 2.0 * self.b) * s + self.c
        }

        /// The parameter `s` in 0..=1 where this coordinate equals `v` (in 0..=1). The
        /// coordinate must rise over 0..=1, as `x` does when its control points lie in 0..=1.
        fn solve(&self, v: f64) -> f64 {
            const EPSILON: f64 = 1e-9;
            // Newton's method converges in a few steps where the slope is not flat.
            let mut s = v;
            for _ in 0..8 {
                let error = self.at(s) - v;
                if error.abs() < EPSILON {
                    return s;
                }
                let slope = self.slope(s);
                if slope.abs() < 1e-6 {
                    break;
                }
                s -= error / slope;
                if !(0.0..=1.0).contains(&s) {
                    break;
                }
            }
            // Where it is flat (both curves here start or end flat), bisection always works.
            let (mut low, mut high) = (0.0, 1.0);
            s = v;
            for _ in 0..64 {
                let x = self.at(s);
                if (x - v).abs() < EPSILON {
                    break;
                }
                if x < v {
                    low = s;
                } else {
                    high = s;
                }
                s = (low + high) / 2.0;
            }
            s
        }
    }
}
