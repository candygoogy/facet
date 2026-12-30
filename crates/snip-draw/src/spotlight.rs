//! Lights are exact source rectangles. A picked part keeps only its geometry
//! and hit point so the editor can recover its wheel levels after undo.
use snip_geometry::{Point, Rect, Zone};

/// One light, added by hand or from the frozen picker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Light {
    /// Half-open source pixels, before zoom and framing.
    pub rect: Rect,
    /// Where this part was picked and which kind it was.
    pub part: Option<(Point, Zone)>,
}

/// The dimming below the drawing in one document revision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spotlight {
    /// In insertion order, oldest first.
    pub lights: Vec<Light>,
    /// Percent of black outside the lights.
    pub dim: u8,
    /// Background softness, from 0 to 100.
    pub blur: u8,
}

impl Default for Spotlight {
    fn default() -> Self {
        Self {
            lights: Vec::new(),
            dim: 60,
            blur: 0,
        }
    }
}

impl Spotlight {
    /// Repeat removes the selected rectangle, even without Shift.
    pub fn toggle(&mut self, light: Light, add: bool) {
        if let Some(i) = self.lights.iter().position(|l| l.rect == light.rect) {
            self.lights.remove(i);
            return;
        }
        if !add {
            self.lights.clear();
        } else if self.lights.len() == 3 {
            self.lights.remove(0);
        }
        self.lights.push(light);
    }
    /// The changed level becomes the most recently chosen part.
    pub fn change_level(&mut self, index: usize, light: Light) {
        if self
            .lights
            .get(index)
            .is_none_or(|old| old.rect == light.rect)
        {
            return;
        }
        self.lights.remove(index);
        self.lights.retain(|l| l.rect != light.rect);
        self.lights.push(light);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Document;
    use crate::{
        PictureChange,
        frame::{Background, Frame},
    };
    use snip_geometry::Size;

    fn area(x: i32) -> Light {
        Light {
            rect: Rect {
                left: x,
                top: 2,
                right: x + 15,
                bottom: 24,
            },
            part: None,
        }
    }
    #[test]
    fn shift_and_repeat_respect_age_even_when_lights_overlap() {
        let mut lights = Spotlight::default();
        assert_eq!((lights.dim, lights.blur), (60, 0));
        for x in 0..4 {
            lights.toggle(area(x), true);
        }
        assert_eq!(lights.lights, [area(1), area(2), area(3)]);
        lights.toggle(area(2), false);
        assert_eq!(lights.lights, [area(1), area(3)]);
        lights.toggle(area(5), false);
        assert_eq!(lights.lights, [area(5)]);
        lights.toggle(area(5), true);
        assert!(lights.lights.is_empty());
    }
    #[test]
    fn stepping_onto_another_light_never_counts_it_twice() {
        let mut lights = Spotlight::default();
        for x in 0..3 {
            lights.toggle(area(x), true);
        }
        lights.change_level(0, area(1));
        assert_eq!(lights.lights, [area(2), area(1)]);
    }
    #[test]
    fn each_click_and_whole_slider_drag_undo_separately_and_clear_keeps_frame() {
        let mut doc = Document::new(Size { w: 100, h: 50 });
        let mut lights = Spotlight::default();
        lights.toggle(area(1), false);
        assert!(doc.set_spotlight(lights.clone(), false));
        assert_eq!(doc.picture_change(), PictureChange::Paint);
        let snapshot = doc.copy_for_painting();
        lights.dim = 25;
        assert!(doc.set_spotlight(lights.clone(), false));
        let revision = doc.revision();
        lights.dim = 30;
        assert!(doc.set_spotlight(lights.clone(), true));
        assert_ne!(doc.revision(), revision);
        assert!(doc.undo());
        assert_eq!(doc.spotlight(), snapshot.spotlight());
        assert!(doc.undo());
        assert_eq!(doc.picture_change(), PictureChange::Original);
        assert!(doc.redo() && doc.redo());
        doc.mark_saved();
        lights.blur = 31;
        assert!(doc.set_spotlight(lights.clone(), true));
        assert!(doc.undo());
        assert!(!doc.is_modified());
        assert!(doc.set_frame(Some(Frame {
            shape: Default::default(),
            background: Background::None
        })));
        assert!(doc.set_spotlight(Spotlight::default(), false));
        assert!(doc.frame().is_some() && doc.spotlight().is_none());
        assert!(doc.undo());
        assert_eq!(doc.spotlight().unwrap().dim, 30);
        assert!(doc.frame().is_some());
        assert_eq!(snapshot.spotlight().unwrap().dim, 60);
    }
}
