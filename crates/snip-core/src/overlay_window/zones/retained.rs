//! Geometry alone crosses the capture boundary. Window ids, names and
//! providers never enter the editor or its undo history.
use super::*;

const LIMIT: usize = 4_000;

#[derive(Debug)]
struct Window {
    bounds: Rect,
    tree: Option<ZoneTree>,
}

/// Shared with the preview, recovery and any late notification decoder.
#[derive(Debug)]
pub(crate) struct Parts {
    windows: Vec<Window>,
    monitors: Vec<(Rect, u32)>,
}

pub(crate) type Retained = Option<Arc<Parts>>;

impl Parts {
    /// One scale for the picture, from the monitor contributing the most pixels.
    pub(crate) fn capture_scale(&self) -> Option<u32> {
        self.monitors
            .iter()
            .max_by_key(|(r, _)| u64::from(r.width()) * u64::from(r.height()))
            .map(|&(_, scale)| scale)
    }
}

impl State {
    pub(in crate::overlay_window) fn capture_parts(
        &self,
        s: &Session,
        result: &super::super::OverlayResult,
    ) -> Retained {
        use super::super::OverlayResult::*;
        let bounds = match result {
            Copy(r, _) | CopyPngFile(r, _) | SaveAs(r, _) | Pin(r, _) => r.bounds(),
            _ => return None,
        };
        if !s.zones.began || self.rectangle_zones == RectangleZones::Off {
            return None;
        }
        let src = self.zone_source.as_ref()?;
        let list = zone_windows(&s.selection, src.as_ref())?;
        let mut left = LIMIT;
        let mut windows = Vec::new();
        for w in list {
            if left == 0 {
                break;
            }
            let Some(r) = w.bounds.intersect(&bounds) else {
                continue;
            };
            if own_window(&self.windows, w.id) {
                continue;
            }
            // is_desktop can access the desktop on a cache miss. An unseen
            // window can cover a known part, but supplies no picks of its own.
            let tree = (self.rectangle_zones == RectangleZones::Parts)
                .then(|| zone_tree(&s.card_trees, src.as_ref(), w.id))
                .flatten()
                .and_then(|t| t.captured(bounds, &mut left));
            let bounds = r.translate(-bounds.left, -bounds.top);
            let tree = tree.or_else(|| {
                left -= 1;
                (s.zones.window == Some(w.id)).then(|| ZoneTree::new(bounds, []))
            });
            windows.push(Window { bounds, tree });
        }
        if !windows.iter().any(|w| w.tree.is_some()) {
            return None;
        }
        let monitors = self
            .layout
            .monitors()
            .iter()
            .filter_map(|m| {
                Some((
                    m.bounds
                        .intersect(&bounds)?
                        .translate(-bounds.left, -bounds.top),
                    m.scale_percent,
                ))
            })
            .collect();
        Some(Arc::new(Parts { windows, monitors }))
    }
}

/// Reuse the capture walk, its occlusion cache and its wheel levels. This
/// workspace exists only while the editor is using Spotlight.
#[derive(Default)]
pub(crate) struct Picker(ZoneHover);

impl Picker {
    pub(crate) fn pick(
        &mut self,
        parts: &Parts,
        at: Point,
        crop: Rect,
        wheel: Option<(Rect, i32)>,
    ) -> Option<Zone> {
        let index = parts.windows.iter().position(|w| w.bounds.contains(at))?;
        let window = &parts.windows[index];
        let tree = window.tree.as_ref()?;
        let (monitor, percent) = parts
            .monitors
            .iter()
            .copied()
            .find(|(r, _)| r.contains(at))?;
        let scale = ZoneScale::new(percent);
        let work = &mut self.0;
        work.level.reset();
        let near = tree.chain_into(at, &mut work.chain);
        let id = index as u64;
        let key = (index, id, window.bounds);
        if work.occluders_for != Some(key) {
            work.collect_occluders(
                key,
                parts.windows[..index]
                    .iter()
                    .filter_map(|w| w.bounds.intersect(&window.bounds)),
            );
        }
        work.chain.retain_mut(|z| {
            let bounds = if z.kind == ZoneKind::Window {
                crop
            } else {
                monitor
            };
            let Some(r) = z.rect.intersect(&bounds).and_then(|r| r.intersect(&crop)) else {
                return false;
            };
            z.rect = r;
            r.contains(at) || r.contains(near)
        });
        if !work.occluders.is_empty() {
            work.uncovered.clone_from(&work.chain);
            work.uncovered_at = near;
            work.clip_chain(id, at, scale, None);
        }
        let default = work.level.build(&mut work.chain, scale)?;
        if wheel.is_some() && work.occluders.is_empty() {
            work.level.expand_wheel(tree, at, scale, &mut work.chain);
            work.chain.retain(|z| {
                z.rect.intersect(&crop) == Some(z.rect)
                    && (z.kind == ZoneKind::Window || z.rect.intersect(&monitor) == Some(z.rect))
            });
        }
        match wheel {
            None => Some(default),
            Some((held, steps)) => work.level.wheel_from(&work.chain, held, steps),
        }
    }

    pub(crate) fn contains(&self, r: Rect) -> bool {
        self.0.chain.iter().any(|z| z.rect == r)
    }
}

#[cfg(test)]
impl Parts {
    /// The parts of one window, `tree`, on a monitor at `scale` percent.
    pub(crate) fn of(tree: ZoneTree, scale: u32) -> Arc<Self> {
        let bounds = tree.window().rect;
        Arc::new(Self {
            windows: vec![Window {
                bounds,
                tree: Some(tree),
            }],
            monitors: vec![(bounds, scale)],
        })
    }

    pub(crate) fn sample() -> Arc<Self> {
        let bounds = Rect {
            left: 0,
            top: 0,
            right: 640,
            bottom: 400,
        };
        let part = |left, top, right, bottom| Zone {
            rect: Rect {
                left,
                top,
                right,
                bottom,
            },
            kind: ZoneKind::Part,
            depth: 1,
            raw_depth: 0,
            control: 50000,
        };
        let tree = ZoneTree::new(bounds, [part(40, 40, 520, 260), part(80, 60, 240, 128)]);
        Self::from_tree(bounds, tree)
    }

    pub(crate) fn from_tree(bounds: Rect, tree: ZoneTree) -> Arc<Self> {
        Arc::new(Self {
            windows: vec![Window {
                bounds,
                tree: Some(tree),
            }],
            monitors: vec![(bounds, 100)],
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spotlight_wheels_through_visible_levels_under_the_pointer() {
        let rect = |left, top, right, bottom| Rect {
            left,
            top,
            right,
            bottom,
        };
        let bounds = rect(0, 0, 1000, 800);
        let pane = Zone {
            rect: rect(100, 300, 990, 700),
            kind: ZoneKind::Child,
            depth: 1,
            raw_depth: 0,
            control: 0,
        };
        let parts = Parts {
            windows: vec![
                Window {
                    bounds: rect(600, 0, 1000, 400),
                    tree: None,
                },
                Window {
                    bounds,
                    tree: Some(ZoneTree::new(bounds, [pane])),
                },
            ],
            monitors: vec![(bounds, 100)],
        };
        let sample = Parts::sample();
        for (tree, p, crop, child, parent, round_trip) in [
            (
                &parts,
                Point { x: 450, y: 450 },
                bounds,
                rect(100, 400, 990, 700),
                rect(0, 400, 1000, 800),
                false,
            ),
            (
                sample.as_ref(),
                Point { x: 100, y: 80 },
                sample.windows[0].bounds,
                rect(80, 60, 240, 128),
                rect(40, 40, 520, 260),
                true,
            ),
        ] {
            let mut picker = Picker::default();
            let leaf = picker
                .pick(tree, p, crop, None)
                .unwrap_or_else(|| panic!("leaf at {p:?}"));
            assert_eq!(leaf.rect, child, "{p:?}");
            let up = |picker: &mut Picker, r| {
                picker
                    .pick(tree, p, crop, Some((r, 1)))
                    .unwrap_or_else(|| panic!("parent at {p:?}"))
            };
            assert_eq!(up(&mut picker, child).rect, parent, "{p:?}");
            if round_trip {
                assert_eq!(up(&mut picker, parent).rect, crop);
                assert_eq!(picker.pick(tree, p, crop, Some((crop, -2))), Some(leaf));
            }
        }
    }
}
