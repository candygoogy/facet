//! Keep the exact native samples independently of frame geometry.
use super::*;
use crate::{Renderer, SpotlightLayer};
use snip_draw::frame::{protected, samples};
use snip_geometry::Point;
use std::collections::BTreeMap;
use std::sync::Arc;

/// A bounded grid of visible colours for the Match preview.
pub struct Samples {
    crop: Rect,
    values: Bitmap,
}

impl Samples {
    fn new(crop: Rect) -> Self {
        Self {
            crop,
            values: Bitmap::new(Size {
                w: crop.width().min(128),
                h: crop.height().min(128),
            }),
        }
    }

    /// Every point outside the excluded masks can be read independently.
    pub fn independent(doc: &Document) -> bool {
        !doc.paints_foreground()
            || (doc.spotlight().is_none_or(|s| s.blur == 0)
                && doc.objects().all(|(_, o)| protected(o).is_some()))
    }

    /// Colour-only Spotlight is pointwise. Run the native colour matrix on
    /// just the grid and keep the original sample inside each light.
    pub fn gather(r: &Renderer, base: &Bitmap, doc: &Document, crop: Rect) -> Option<Self> {
        if !Self::independent(doc) || bounds(base.size).intersect(&crop) != Some(crop) {
            return None;
        }
        let mut out = Self::new(crop);
        let pixels = out.values.bgra.as_chunks_mut::<4>().0;
        samples(crop, doc, |i, p| {
            pixels[i] = base.pixel(p.x as u32, p.y as u32).unwrap_or_default();
        });
        if let Some(spot) = doc.spotlight() {
            let image = r.image(&out.values).ok()?;
            let mut target = r.offscreen(out.values.size).ok()?;
            let area = bounds(out.values.size);
            let mut p = target.begin().ok()?;
            p.clear([0; 4]);
            let mut layer = SpotlightLayer::default();
            layer.prepare(
                &mut p,
                &image,
                &Document::new(out.values.size),
                area,
                area,
                spot.dim,
                0,
                None,
            );
            layer.paint(&mut p, &image, area, area.into(), &[], 1.);
            // The samples are not evenly spaced. Translate the native mask
            // to each sampled corner pixel instead of shrinking the arc or
            // reading a full-size picture. Straight edges need no masking.
            let radius = doc.light_radius();
            let corner = |q: Point| {
                spot.lights.iter().any(|l| {
                    let a = l.rect;
                    a.contains(q)
                        && ((q.x - a.left).min(a.right - 1 - q.x) as f32) < radius
                        && ((q.y - a.top).min(a.bottom - 1 - q.y) as f32) < radius
                })
            };
            samples(crop, doc, |i, q| {
                if !corner(q) {
                    return;
                }
                let at = Point {
                    x: i as i32 % area.right,
                    y: i as i32 / area.right,
                };
                let masks = spot
                    .lights
                    .iter()
                    .map(|l| l.rect.translate(at.x - q.x, at.y - q.y).into());
                p.clip(Rect::from_points(at, at).into(), |p| {
                    SpotlightLayer::light_mask(p, masks, radius, |p| {
                        p.bitmap(&image, area, area.into())
                    });
                });
            });
            p.finish().ok()?;
            let dim = target.read_back().ok()?;
            let shaded = dim.bgra.as_chunks::<4>().0;
            let pixels = out.values.bgra.as_chunks_mut::<4>().0;
            samples(crop, doc, |i, p| {
                if !spot.lights.iter().any(|l| l.rect.contains(p)) || corner(p) {
                    pixels[i] = shaded[i];
                }
            });
        }
        Some(out)
    }

    /// Render native patches off the editor thread. At most one 128-square
    /// patch per grid point, and only the grid survives the request.
    pub fn painted(
        r: &Renderer,
        base: &Arc<Bitmap>,
        doc: &Document,
        crop: Rect,
        obsolete: impl Fn() -> bool,
    ) -> Option<Self> {
        let mut out = Self::new(crop);
        let mut patches = BTreeMap::<(i32, i32), Vec<(usize, Point)>>::new();
        samples(crop, doc, |i, p| {
            patches
                .entry((p.y / 128, p.x / 128))
                .or_default()
                .push((i, p));
        });
        let image = r.image_of(base).ok()?;
        let pixels = out.values.bgra.as_chunks_mut::<4>().0;
        for points in patches.values() {
            if obsolete() {
                return None;
            }
            let area = points
                .iter()
                .map(|(_, p)| Rect {
                    left: p.x,
                    top: p.y,
                    right: p.x + 1,
                    bottom: p.y + 1,
                })
                .reduce(|a, b| a.union(&b))?;
            let patch = crate::sample_picture(r, &image, doc, crop, area)?;
            for &(i, p) in points {
                pixels[i] = patch.pixel((p.x - area.left) as u32, (p.y - area.top) as u32)?;
            }
        }
        Some(out)
    }

    /// Apply the current rounded corners and the very same weighting as export.
    pub fn hue(&self, doc: &Document, layout: Layout) -> Option<f32> {
        if self.crop != layout.source() {
            return None;
        }
        let pixels = self.values.bgra.as_chunks::<4>().0;
        snip_draw::frame::accent_samples(layout, doc, |index, _| pixels[index])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use snip_draw::{
        Redaction,
        spotlight::{Light, Spotlight},
    };
    use snip_geometry::Region;

    #[test]
    fn neighbouring_grid_cells_keep_their_own_colour_on_odd_sized_pictures() {
        let size = Size { w: 129, h: 129 };
        let crop = bounds(size);
        let doc = Document::new(size);
        let mut grid = Samples::new(crop);
        let mut full = Bitmap::new(size);
        // Only one saturated blue cell and one red. Cell zero must not
        // get an extra vote from its neighbour when the stride is 129/128.
        for (x, colour) in [(0, [0, 0, 255, 255]), (2, [255, 0, 0, 255])] {
            grid.values.bgra.as_chunks_mut::<4>().0[x] = colour;
            full.bgra.as_chunks_mut::<4>().0[x] = colour;
        }
        let sheet = Layout::new(
            crop,
            Shape {
                corners: 0,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            grid.hue(&doc, sheet),
            hue(&doc, sheet, Picture::Finished(&full))
        );
    }

    #[test]
    fn picker_and_match_use_the_finished_cropped_picture() {
        let r = Renderer::new(crate::Backend::Software).unwrap();
        let size = Size { w: 313, h: 154 };
        let crop = Rect {
            left: 31,
            top: 11,
            right: 287,
            bottom: 139,
        };
        let mut base = Bitmap::new(size);
        for (i, p) in base.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *p = if i % 313 < 95 {
                [255, 0, 0, 255]
            } else {
                [0, 0, 255, 255]
            };
        }
        let mut doc = Document::new(size);
        doc.set_crop(Some(crop));
        doc.set_spotlight(
            Spotlight {
                dim: 60,
                blur: 0,
                lights: vec![Light {
                    rect: Rect { right: 95, ..crop },
                    part: None,
                }],
            },
            false,
        );
        let image = r.image(&base).unwrap();
        let patch = Rect {
            left: 98,
            top: 40,
            right: 109,
            bottom: 51,
        };
        for boxed in [false, true] {
            if boxed {
                doc.add(Object::Redaction(Redaction { rect: patch.into() }));
            }
            let full = crate::flatten_image(
                &r,
                &base,
                &image,
                &doc,
                Point::default(),
                &Region::Rect(crop),
            )
            .unwrap();
            let picked = crate::sample_picture(&r, &image, &doc, crop, patch).unwrap();
            assert_eq!(picked.pixel(0, 0), full.pixel(67, 29));
            assert_eq!(
                picked.pixel(0, 0),
                Some([0, 0, if boxed { 0 } else { 102 }, 255])
            );
            let grid = Samples::gather(&r, &base, &doc, crop).unwrap();
            for corners in [0, 13, 32] {
                let sheet = Layout::new(
                    crop,
                    Shape {
                        corners,
                        ..Default::default()
                    },
                )
                .unwrap();
                let expected = hue(&doc, sheet, Picture::Finished(&full));
                assert_eq!(grid.hue(&doc, sheet), expected);
                assert_eq!(expected.unwrap().round(), 240.);
            }
            assert!(
                hue(
                    &doc,
                    Layout::new(crop, Shape::default()).unwrap(),
                    Picture::Rows {
                        base: &base,
                        strips: &[]
                    }
                )
                .is_none()
            );
        }
        assert!(crate::sample_picture(&r, &image, &doc, crop, crop).is_none());
    }

    #[test]
    fn native_grid_discards_stale_results_and_reweights_without_rereading() {
        let r = Renderer::new(crate::Backend::Software).unwrap();
        let size = Size { w: 512, h: 290 };
        let crop = Rect {
            left: 16,
            top: 11,
            right: 502,
            bottom: 283,
        };
        let mut base = Bitmap::new(size);
        for (i, p) in base.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *p = if i % 512 < 158 {
                [255, 0, 0, 255]
            } else {
                [0, 0, 255, 255]
            };
        }
        let base = Arc::new(base);
        let mut doc = Document::new(size);
        doc.set_crop(Some(crop));
        doc.set_spotlight(
            Spotlight {
                dim: 60,
                blur: 100,
                lights: vec![Light {
                    rect: Rect { right: 158, ..crop },
                    part: None,
                }],
            },
            false,
        );
        doc.add(Object::Redaction(Redaction {
            rect: Rect {
                left: 16,
                top: 11,
                right: 158,
                bottom: 283,
            }
            .into(),
        }));
        assert!(!Samples::independent(&doc));
        assert!(Samples::painted(&r, &base, &doc, crop, || true).is_none());
        let grid = Samples::painted(&r, &base, &doc, crop, || false).unwrap();
        let full = crate::flatten(&r, &base, &doc, Point::default(), &Region::Rect(crop)).unwrap();
        for corners in [0, 13, 32] {
            let sheet = Layout::new(
                crop,
                Shape {
                    corners,
                    ..Default::default()
                },
            )
            .unwrap();
            assert_eq!(
                grid.hue(&doc, sheet),
                hue(&doc, sheet, Picture::Finished(&full))
            );
        }
        assert!(grid.values.bgra.len() <= 128 * 128 * 4);
    }
}
