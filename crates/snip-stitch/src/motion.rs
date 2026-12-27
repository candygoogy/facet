//! Cheap displacement check between the last joined frame and the latest one.
//! Nothing is accumulated between frames. Missing a frame cannot introduce drift.

use std::collections::HashMap;

/// Find a single downward scroll distance supported by unique horizontal strips
/// in separated rows and columns. A stationary sidebar casts no votes. A split
/// vote (for example during a relayout) leaves the position unknown. The caller
/// must still check the report, layout, full overlap and seam before taking rows.
pub fn measured_shift(width: usize, old: &[u8], new: &[u8]) -> Option<usize> {
    const STRIP: usize = 32 * 4;
    let stride = width.checked_mul(4)?;
    if stride < STRIP * 2 || old.len() != new.len() || !old.len().is_multiple_of(stride) {
        return None;
    }
    let h = old.len() / stride;
    let lanes = (stride / STRIP).min(8);
    let mut votes = vec![Evidence::default(); h];
    let mut index = HashMap::with_capacity(h);
    let mut moving = 0;
    for lane in 0..lanes {
        let start = (stride / 4 * (2 * lane + 1) / (2 * lanes)) * 4 - STRIP / 2;
        let strip = start..start + STRIP;
        index.clear();
        // Repeated rows, including blank paper, identify no position. A strip
        // repeated in either frame never votes, even if it matches the report.
        for (r, row) in old.chunks_exact(stride).enumerate() {
            index
                .entry(&row[strip.clone()])
                .and_modify(|pair: &mut (usize, Option<usize>)| pair.0 = h)
                .or_insert((r, None));
        }
        for (r, row) in new.chunks_exact(stride).enumerate() {
            if let Some((was, now)) = index.get_mut(&row[strip.clone()])
                && now.replace(r).is_some()
            {
                *was = h;
            }
        }
        for &(was, now) in index.values() {
            if let Some(r) = now
                && was < h
                && was != r
            {
                moving += 1;
                if was > r {
                    let v = &mut votes[was - r];
                    v.n += 1;
                    v.first = v.first.min(r);
                    v.last = v.last.max(r);
                    v.lanes |= 1 << lane;
                }
            }
        }
    }
    let (shift, v) = votes.iter().enumerate().max_by_key(|(_, v)| v.n)?;
    (v.n >= 24
        && v.n * 10 >= moving * 9
        && v.lanes.count_ones() >= 2
        && v.last - v.first >= h / 5
        && shift <= h / 2)
        .then_some(shift)
}

#[derive(Clone, Copy)]
struct Evidence {
    n: usize,
    first: usize,
    last: usize,
    lanes: u8,
}

impl Default for Evidence {
    fn default() -> Self {
        Self {
            n: 0,
            first: usize::MAX,
            last: 0,
            lanes: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_single_shift_has_a_place() {
        let frame = |left: usize, right: usize, period: usize| {
            let mut rows = vec![];
            for y in 0..160 {
                for d in [0, left, right, 0] {
                    rows.extend([(y + d) as u8 % period as u8; 32 * 4]);
                }
            }
            rows
        };
        let was = frame(0, 0, 255);
        assert_eq!(measured_shift(128, &was, &frame(54, 54, 255)), Some(54));
        assert_eq!(measured_shift(128, &was, &frame(54, 55, 255)), None);
        assert_eq!(
            measured_shift(128, &frame(0, 0, 20), &frame(21, 21, 20)),
            None
        );
        assert_eq!(measured_shift(128, &was, &was), None);
    }
}
