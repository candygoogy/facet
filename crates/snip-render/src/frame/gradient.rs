//! The board's linear washes and elliptical highlights. Positions and stops
//! are fractions of the outside sheet, never fractions of a requested tile.

use snip_geometry::Size;

type Rgb = [f32; 3];

#[derive(Clone, Copy)]
struct Light {
    rgb: Rgb,
    centre: [f32; 2],
    reach: [f32; 2],
}

#[derive(Clone, Copy)]
pub(super) struct Gradient {
    start: Rgb,
    middle: Option<Rgb>,
    end: Rgb,
    step: [f32; 2],
    lights: [Option<Light>; 2],
}

impl Gradient {
    fn new(size: Size, angle: f32, start: u32, end: u32) -> Self {
        let (x, y) = (180. - angle).to_radians().sin_cos();
        let length = x * size.w as f32 + y * size.h as f32;
        Self {
            start: rgb(start),
            end: rgb(end),
            middle: None,
            step: [x / length, y / length],
            lights: [None, None],
        }
    }

    fn light(mut self, size: Size, colour: u32, centre: [f32; 2], radii: [f32; 2]) -> Self {
        let (w, h) = (size.w as f32, size.h as f32);
        let index = usize::from(self.lights[0].is_some());
        self.lights[index] = Some(Light {
            rgb: rgb(colour),
            centre: [w * centre[0], h * centre[1]],
            reach: [1. / (w * radii[0]), 1. / (h * radii[1])],
        });
        self
    }

    pub(super) fn preset(s: Size, index: u8) -> Option<Self> {
        Some(match index {
            0 => Self::new(s, 135., 0xffb88a, 0xe8497a),
            1 => Self::new(s, 135., 0xa4e3d6, 0x2b7fa8),
            2 => Self::new(s, 135., 0xf58a6b, 0x7a4fc0).light(s, 0xffe29a, [0., 0.], [0.55, 0.66]),
            3 => Self {
                middle: Some(rgb(0x0b1626)),
                ..Self::new(s, 160., 0x16324f, 0x274b6d)
            },
            4 => Self::new(s, 150., 0xe9e2f7, 0xb7cdf2).light(s, 0xffffff, [1., 0.], [0.55, 0.66]),
            5 => Self::new(s, 150., 0xd9d4c7, 0xa59f90),
            _ => return None,
        })
    }

    // Shift the nearest art-directed palette by the difference in hue. Keep
    // the lightness, chroma and relative hues of its highlights and shadows.
    pub(super) fn matched(s: Size, index: u8, hue: Option<f32>) -> Option<Self> {
        let Some(hue) = hue else {
            return Some(match index {
                0 => Self::new(s, 135., 0xc3cdd6, 0x637180).light(
                    s,
                    0xe6edf2,
                    [0.1, 0.],
                    [0.54, 0.66],
                ),
                1 => {
                    Self::new(s, 160., 0x626e80, 0x252c39).light(s, 0x9ea9b7, [1., 0.], [0.6, 0.7])
                }
                2 => Self::new(s, 150., 0xf4f5f6, 0xced3da),
                _ => return None,
            });
        };
        let (base, mut g) = match (hue, index) {
            (90.0..187.0, 0) => (
                157.,
                Self::new(s, 135., 0x8cc49a, 0x3f9172)
                    .light(s, 0x1f6b52, [0.95, 0.90], [0.585, 0.65])
                    .light(s, 0xcfe8b8, [0.12, 0.08], [0.54, 0.66]),
            ),
            (90.0..187.0, 1) => (
                157.,
                Self::new(s, 160., 0xb7d8a4, 0x4f9a80).light(s, 0xf3e3b0, [0.90, 0.], [0.6, 0.72]),
            ),
            (90.0..187.0, 2) => (157., Self::new(s, 150., 0xe6f1dc, 0xb9d9bd)),
            (187.0..300.0, 0) => (
                217.,
                Self::new(s, 135., 0x4d8fd0, 0x34509c)
                    .light(s, 0x1b2f6b, [1., 1.], [0.558, 0.682])
                    .light(s, 0x7fd0e8, [0.08, 0.], [0.522, 0.638]),
            ),
            (187.0..300.0, 1) => (
                217.,
                Self::new(s, 170., 0x4aa3b8, 0x27406f).light(s, 0xa8e6d8, [1., 0.], [0.55, 0.605]),
            ),
            (187.0..300.0, 2) => (217., Self::new(s, 150., 0xdcebf5, 0xa9c5e0)),
            (_, 0) => (
                24.,
                Self::new(s, 135., 0xf9a05a, 0xe0603a)
                    .light(s, 0xc2352f, [1., 1.], [0.558, 0.682])
                    .light(s, 0xffd9a0, [0.1, 0.], [0.54, 0.66]),
            ),
            (_, 1) => (
                24.,
                Self::new(s, 170., 0xf6b27a, 0xd8574a).light(s, 0xffe7c4, [1., 0.], [0.6, 0.66]),
            ),
            (_, 2) => (24., Self::new(s, 150., 0xfdf0e2, 0xf6cfae)),
            _ => return None,
        };
        for colour in [&mut g.start, &mut g.end]
            .into_iter()
            .chain(g.lights.iter_mut().flatten().map(|l| &mut l.rgb))
        {
            *colour = rotate(*colour, (hue - base) / 60.);
        }
        Some(g)
    }

    pub(super) fn at(&self, x: f32, y: f32) -> [u8; 4] {
        let t = self.step[0] * x + self.step[1] * y;
        let mut colour = match self.middle {
            None => mix(self.start, self.end, t),
            Some(m) if t < 0.6 => mix(self.start, m, t / 0.6),
            Some(m) => mix(m, self.end, (t - 0.6) / 0.4),
        };
        for light in self.lights.iter().flatten() {
            let dx = (x - light.centre[0]) * light.reach[0];
            let dy = (y - light.centre[1]) * light.reach[1];
            let d = dx * dx + dy * dy;
            if d < 1. {
                colour = mix(light.rgb, colour, d.sqrt());
            }
        }
        let [r, g, b] = colour.map(|v| (v + 0.5) as u8);
        [b, g, r, 255]
    }
}

fn rgb(hex: u32) -> Rgb {
    let [_, r, g, b] = hex.to_be_bytes();
    [r, g, b].map(f32::from)
}

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    std::array::from_fn(|i| a[i] + t * (b[i] - a[i]))
}

fn rotate([r, g, b]: Rgb, sectors: f32) -> Rgb {
    let peak = r.max(g).max(b);
    let low = r.min(g).min(b);
    let c = peak - low;
    if c == 0. {
        return [r, g, b];
    }
    let h = if peak == r {
        (g - b) / c
    } else if peak == g {
        2. + (b - r) / c
    } else {
        4. + (r - g) / c
    };
    [0., 4., 2.].map(|offset| {
        low + c * (((h + sectors + offset).rem_euclid(6.) - 3.).abs() - 1.).clamp(0., 1.)
    })
}
