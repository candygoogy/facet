//! A horizontal slider (the thickness in the pen, highlighter and shapes flyouts).

use snip_geometry::Rect;

/// A slider: its track and thumb in physical pixels, its range and value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Slider {
    /// The track the thumb runs along.
    pub track: Rect,
    /// The thumb, centred on the value's place on the track.
    pub thumb: Rect,
    /// The value at the track's left end.
    pub min: f32,
    /// The value at its right end.
    pub max: f32,
    /// The value now.
    pub value: f32,
}

impl Slider {
    /// A slider along `track` with its thumb `thumb_px` across at `value`.
    pub(crate) fn new(track: Rect, thumb_px: i32, min: f32, max: f32, value: f32) -> Slider {
        let mut s = Slider {
            track,
            thumb: Rect::default(),
            min,
            max,
            value: value.clamp(min, max),
        };
        let x = s.x_of(s.value);
        let cy = (track.top + track.bottom) / 2;
        s.thumb = Rect {
            left: x - thumb_px / 2,
            top: cy - thumb_px / 2,
            right: x - thumb_px / 2 + thumb_px,
            bottom: cy - thumb_px / 2 + thumb_px,
        };
        s
    }

    /// The value at horizontal position `x`, whole units, clamped to the range.
    pub fn value_at(&self, x: i32) -> f32 {
        let w = (self.track.right - self.track.left).max(1) as f32;
        let t = ((x - self.track.left) as f32 / w).clamp(0.0, 1.0);
        (self.min + t * (self.max - self.min)).round()
    }

    /// The value after `delta` arrow-key presses, one unit each, clamped to the range.
    pub fn step(&self, delta: i32) -> f32 {
        (self.value + delta as f32).clamp(self.min, self.max)
    }

    /// The slider at `value` (clamped to the range), its thumb moved there.
    pub(crate) fn set_value(&mut self, value: f32) {
        self.value = value.clamp(self.min, self.max);
        let w = self.thumb.right - self.thumb.left;
        let left = self.x_of(self.value) - w / 2;
        self.thumb.left = left;
        self.thumb.right = left + w;
    }

    /// Where `value` sits on the track.
    pub(crate) fn x_of(&self, value: f32) -> i32 {
        let span = (self.max - self.min).max(f32::EPSILON);
        let t = ((value - self.min) / span).clamp(0.0, 1.0);
        self.track.left + (t * (self.track.right - self.track.left) as f32).round() as i32
    }
}
