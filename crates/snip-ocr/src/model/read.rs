//! Deskew, recognise and locate words within a line. Reader coordinates are
//! measured in the resampled 48-pixel-high image, before right padding.

use rten_tensor::{NdTensor, Tensor, prelude::*};
use snip_geometry::{Bitmap, RectF};
use snip_text::{Line, Recognised, Word};

use super::{Engine, Strip, sample, sample_grid};

const HEIGHT: usize = 48;
// Keep the full vertical resolution for accents. Sampling 38 columns per
// line height instead of 48 cuts the number of large CTC rows while
// preserving overall letter and word accuracy on the screenshot corpus.
const COLUMNS_PER_HEIGHT: f32 = 38.;
const STEP: usize = 8;
// Bound both the largest attention matrix and the large CTC output (18,710
// floats per step). Also limit the total work a noisy selection can trigger.
const MAX_WIDTH: usize = 4096;
const MAX_BATCH_WIDTH: usize = 6656;
const TOTAL_WIDTH: usize = 32768;

// Measured in reader columns. At about 12 us per padded column a batch
// setup costs another 350, and 160 finder pixels cost about one. Leave
// room for pipe and setup time in a 300 ms warm scan.
const BATCH_COST: usize = 350;
const SCAN_BUDGET: usize = 24_000;

struct Batch {
    cost: usize,
    count: usize,
    stride: usize,
}

/// Cheapest way to read each prefix of the width-sorted strips. Padding
/// every short line to the width of one outlier can cost more than an
/// extra batch. Choose all the cuts before running the reader even once.
fn plan(
    widths: impl ExactSizeIterator<Item = usize>,
    pixels: usize,
    small: bool,
) -> Option<Vec<Batch>> {
    // Tables can have dozens of tiny cells. Trim their right padding,
    // still charging the full 320 columns against the hard limit.
    let minimum = if !small && widths.len() >= 32 {
        160
    } else {
        320
    };
    let mut best = vec![Batch {
        cost: pixels.div_ceil(160),
        count: 0,
        stride: 0,
    }];
    for (i, w) in widths.enumerate() {
        let stride = w.max(minimum).next_multiple_of(STEP);
        let limit = (i + 1).min(MAX_BATCH_WIDTH / stride);
        // Padding affects the network's predictions. Preserve the old
        // six-line batches for small crops, especially short links.
        let counts = if small {
            let count = limit.min(6);
            count..=count
        } else {
            1..=limit.min(10)
        };
        let batch = counts
            .map(|count| Batch {
                cost: best[i + 1 - count].cost + count * stride + BATCH_COST,
                count,
                stride,
            })
            .min_by_key(|b| b.cost)?;
        best.push(batch);
    }
    (best.last()?.cost <= SCAN_BUDGET).then_some(best)
}

pub(super) fn lines(
    engine: &Engine,
    picture: &Bitmap,
    strips: Vec<Strip>,
    pixels: usize,
) -> Option<Recognised> {
    let mut pending = Vec::new();
    let mut left = TOTAL_WIDTH;
    for strip in strips {
        let w = (strip.width / strip.height * COLUMNS_PER_HEIGHT).ceil() as usize;
        if !(1..=MAX_WIDTH).contains(&w) {
            return None;
        }
        left = left.checked_sub(w.max(320))?;
        pending.push((w, strip));
    }
    pending.sort_unstable_by_key(|&(w, _)| w);
    let small = picture.size.w as usize * picture.size.h as usize <= super::NATIVE_PIXELS;
    let batches = plan(pending.iter().map(|p| p.0), pixels, small)?;
    let mut found = Vec::new();
    let mut end = pending.len();
    while end != 0 {
        let batch = &batches[end];
        let start = end - batch.count;
        recognise_batch(
            engine,
            picture,
            &pending[start..end],
            batch.stride,
            pixels,
            &mut found,
        )?;
        end = start;
    }
    Some(ordered(found))
}

/// RTen runs the pointwise convolutions one image at a time. Feed
/// two parts to the same worker pool and rejoin the small feature
/// tensors before classification. Keep each line's padding unchanged.
fn paired_features(
    reader: &rten::Model,
    input: &NdTensor<f32, 4>,
    start: rten::NodeId,
    cut: rten::NodeId,
) -> Option<rten::Value> {
    let n = input.size(0);
    if n < 2 || std::thread::available_parallelism().ok()?.get() < 2 {
        return None;
    }
    let (left, right) = input.view().split_at(0, n / 2);
    let extract = |part: rten_tensor::NdTensorView<'_, f32, 4>| -> Option<Tensor<f32>> {
        let [features] = reader.run_n(vec![(start, part.into())], [cut], None).ok()?;
        features.try_into().ok()
    };
    let parts = std::thread::scope(|scope| {
        let first = std::thread::Builder::new()
            .spawn_scoped(scope, || extract(left))
            .ok()?;
        let second = extract(right);
        Some([first.join().ok()??, second?])
    })?;
    Some(Tensor::concat(0, &parts).ok()?.into())
}

/// The pinned reader squeezes each step down to 120 features before
/// scoring 18,710 classes. Finish the first run there so RTen can release
/// its convolution buffers before it allocates the scores.
fn staged_scores(reader: &rten::Model, input: &NdTensor<f32, 4>) -> Option<Tensor<f32>> {
    let cut = reader.find_node("p2o.pd_op.squeeze.0.0")?;
    let &start = reader.input_ids().first()?;
    let &end = reader.output_ids().first()?;
    let features = paired_features(reader, input, start, cut).or_else(|| {
        let [features] = reader
            .run_n(vec![(start, input.view().into())], [cut], None)
            .ok()?;
        Some(features)
    })?;
    let [scores] = reader
        .run_n(vec![(cut, features.into())], [end], None)
        .ok()?;
    scores.try_into().ok()
}

fn recognise_batch(
    engine: &Engine,
    picture: &Bitmap,
    batch: &[(usize, Strip)],
    stride: usize,
    finder_pixels: usize,
    found: &mut Vec<(Strip, Line)>,
) -> Option<()> {
    let plane = HEIGHT * stride;
    let mut data = vec![0.; batch.len() * 3 * plane];
    let strips = batch.iter().zip(data.chunks_exact_mut(3 * plane));
    // Do not start a pool just for a small crop enlarged by the reader.
    let parallel =
        finder_pixels >= super::PARALLEL_SAMPLES && batch.len() * plane >= super::PARALLEL_SAMPLES;
    super::sample_parts(strips, parallel, |(&(w, strip), input)| {
        let dx = strip.width / w as f32;
        let dy = strip.height / HEIGHT as f32;
        let mut put = |i: usize, bgr: [f32; 3]| {
            for k in 0..3 {
                input[k * plane + i] = bgr[k] / 127.5 - 1.;
            }
        };
        let xs = (0..w).map(|x| (x as f32 + 0.5) * dx - strip.width / 2.);
        let ys = (0..HEIGHT).map(|y| (y as f32 + 0.5) * dy - strip.height / 2.);
        if strip.sin == 0. {
            sample_grid(
                picture,
                xs.map(|u| strip.x + u),
                ys.map(|v| strip.y + v),
                stride,
                put,
            );
        } else {
            for (y, v) in ys.enumerate() {
                for (x, u) in xs.clone().enumerate() {
                    let (px, py) = strip.project(u, v);
                    put(y * stride + x, sample(picture, px, py));
                }
            }
        }
    })?;
    let input = NdTensor::from_data([batch.len(), 3, HEIGHT, stride], data);
    let output = staged_scores(&engine.reader, &input).or_else(|| {
        // A different graph can still run end to end.
        engine
            .reader
            .run_one(input.view().into(), None)
            .ok()?
            .try_into()
            .ok()
    })?;
    let classes = engine.alphabet.len();
    let steps = stride / STEP;
    if output.shape() != [batch.len(), steps, classes] {
        return None;
    }
    let data = input.data()?;
    for (i, &(w, strip)) in batch.iter().enumerate() {
        let n = steps * classes;
        let scores = &output.data()?[i * n..(i + 1) * n];
        let (chars, confidence) = decode(scores, &engine.alphabet)?;
        // An unfamiliar script often yields isolated Latin lookalikes with
        // low confidence. Do not silently drop such a line from a mixed scan.
        if w > HEIGHT * 2 && (confidence < 0.65 || w > 64 * chars.len())
            || chars
                .iter()
                .any(|&(c, _)| matches!(c, '\u{0370}'..='\u{052f}'))
        {
            return None;
        }
        if confidence < 0.3 {
            continue;
        }
        let ink = Ink::new(
            picture,
            &data[i * 3 * plane..(i + 1) * 3 * plane],
            stride,
            w,
        );
        let line = ink.words(&chars, strip)?;
        found.push((strip, line));
    }
    Some(())
}

/// Greedy CTC. A blank breaks a run, so two equal letters separated by
/// a blank both survive. Keep the time of each letter for word placement.
fn decode(scores: &[f32], alphabet: &[char]) -> Option<(Vec<Peak>, f32)> {
    let mut chars = Vec::new();
    let mut previous = 0;
    let mut confidence = 0.;
    for (t, row) in scores.chunks_exact(alphabet.len()).enumerate() {
        let mut best = 0;
        for (i, &score) in row.iter().enumerate() {
            if score > row[best] {
                best = i;
            }
            // The final operator is Softmax. A majority is unassailable
            // (leave room for rounding). Blanks are at index zero and most
            // Latin letters near it, in an alphabet of over 18,000 classes.
            if score > 0.51 {
                break;
            }
        }
        if best != 0 && best != previous {
            let c = alphabet[best];
            chars.push((c, t * STEP + STEP / 2));
            confidence += row[best];
        }
        previous = best;
    }
    if chars.is_empty() || !confidence.is_finite() {
        return None;
    }
    let mean = confidence / chars.len() as f32;
    Some((chars, mean))
}

/// A decoded character and its horizontal position in reader pixels.
type Peak = (char, usize);

/// Ink in each column of the deskewed reader input.
/// Locate spaces in the actual background near the CTC peaks. This keeps
/// a narrow word selectable beside a wide one, even with proportional type.
struct Ink<'a> {
    picture: &'a Bitmap,
    background: [u8; 3],
    columns: Vec<bool>,
}

impl<'a> Ink<'a> {
    fn new(picture: &'a Bitmap, input: &[f32], stride: usize, w: usize) -> Self {
        let plane = HEIGHT * stride;
        let mut bg = [0.; 3];
        let mut edges = Vec::with_capacity(w * 2);
        for (k, channel) in bg.iter_mut().enumerate() {
            edges.clear();
            for y in [1, HEIGHT - 2] {
                let at = k * plane + y * stride;
                edges.extend_from_slice(&input[at..at + w]);
            }
            *channel = *edges.select_nth_unstable_by(w, f32::total_cmp).1;
        }
        let mut ink = vec![false; w];
        let (blue, rest) = input.split_at(plane);
        let (green, red) = rest.split_at(plane);
        for at in (0..plane).step_by(stride) {
            let b = &blue[at..at + w];
            let g = &green[at..at + w];
            let r = &red[at..at + w];
            for x in 0..w {
                ink[x] |= ((b[x] - bg[0]).abs() > 0.13)
                    | ((g[x] - bg[1]).abs() > 0.13)
                    | ((r[x] - bg[2]).abs() > 0.13);
            }
        }
        Self {
            picture,
            background: bg.map(|c| ((c + 1.) * 127.5).round() as u8),
            columns: ink,
        }
    }

    fn gap(&self, x: usize, left: usize, right: usize) -> usize {
        let mut split = x.clamp(left, right);
        let mut best = 0.;
        let mut start = left;
        // A sentinel after the last column closes a trailing gap even when
        // the search ends at the edge of the strip.
        let columns = self.columns[left..right].iter().copied().chain([true]);
        for (i, ink) in (left..).zip(columns) {
            if ink {
                if start < i {
                    let mid = (start + i) / 2;
                    let score = (i - start) as f32 - 0.5 * mid.abs_diff(x) as f32;
                    if score > best {
                        best = score;
                        split = mid;
                    }
                }
                start = i + 1;
            }
        }
        split
    }

    fn words(&self, chars: &[Peak], strip: Strip) -> Option<Line> {
        let w = self.columns.len();
        let mut words = Vec::new();
        let mut text = String::new();
        let mut left = 0;
        for (i, &(c, pos)) in chars.iter().enumerate() {
            if !c.is_whitespace() {
                text.push(c);
                continue;
            }
            if text.is_empty() {
                continue;
            }
            let before = chars[i - 1].1.min(w);
            let after = chars[i + 1..]
                .iter()
                .find(|(c, _)| !c.is_whitespace())
                .map_or(w, |&(_, x)| x.min(w));
            let right = if after == w {
                w
            } else {
                self.gap(pos, before, after)
            };
            words.push(self.word(std::mem::take(&mut text), left, right, strip)?);
            left = right;
        }
        if !text.is_empty() {
            words.push(self.word(text, left, w, strip)?);
        }
        (!words.is_empty()).then_some(Line { words })
    }

    fn word(&self, text: String, start: usize, end: usize, strip: Strip) -> Option<Word> {
        if start >= end {
            return None;
        }
        // Resampling spreads the edges by up to a pixel. Measure the final
        // bounds directly on the original, in the word's oriented rectangle.
        let dx = strip.width / self.columns.len() as f32;
        let (x, y) = strip.project((start + end) as f32 * dx / 2. - strip.width / 2., 0.);
        let width = (end - start) as f32 * dx;
        let height = strip.height;
        let hw = (width * strip.cos + height * strip.sin.abs()) / 2.;
        let hh = (height * strip.cos + width * strip.sin.abs()) / 2.;
        let size = self.picture.size;
        let left = (x - hw).ceil() as u32;
        let top = (y - hh).ceil() as u32;
        let right = ((x + hw).ceil() as u32).min(size.w);
        let bottom = ((y + hh).ceil() as u32).min(size.h);
        if left >= right || top >= bottom {
            return None;
        }
        let (mut l, mut r, mut t, mut b) = (right, left, bottom, top);
        let (mut low, mut high) = (f32::MAX, f32::MIN);
        // The two ends of the ink on a row give its left and right limits.
        // The projection onto the normal is monotone across that row, so
        // these same two pixels also give its extrema on a tilted line.
        let pixels = self.picture.bgra.as_chunks::<4>().0;
        let ink = |px: &[u8; 4]| (0..3).any(|k| px[k].abs_diff(self.background[k]) > 24);
        for j in top..bottom {
            let at = j as usize * size.w as usize;
            let row = pixels.get(at + left as usize..at + right as usize)?;
            let inside = |&(i, px): &(u32, &[u8; 4])| {
                if !ink(px) {
                    return false;
                }
                let (u, v) = (i as f32 - x, j as f32 - y);
                (v * strip.cos - u * strip.sin).abs() <= height / 2.
                    && (u * strip.cos + v * strip.sin).abs() <= width / 2.
            };
            let mut xs = (left..right).zip(row).filter(inside).map(|(i, _)| i);
            if let Some(first) = xs.next() {
                let last = xs.next_back().unwrap_or(first);
                l = l.min(first);
                r = r.max(last + 1);
                t = t.min(j);
                b = j + 1;
                if strip.sin != 0. {
                    let normal = |i: u32| (j as f32 - y) * strip.cos - (i as f32 - x) * strip.sin;
                    let a = normal(first);
                    let z = normal(last);
                    low = low.min(a).min(z);
                    high = high.max(a).max(z);
                }
            }
        }
        let found = l < r;
        if !found {
            // Very faint text or uneven paper. Keep the whole word.
            (l, r, t, b) = (left, right, top, bottom);
        }
        let rect = RectF {
            left: l as f32,
            top: t as f32,
            right: r as f32,
            bottom: b as f32,
        };
        Some(Word {
            text,
            rect,
            height: if strip.sin == 0. {
                None
            } else if found {
                Some(high - low + 1.)
            } else {
                Some(height)
            },
        })
    }
}

/// Read down the page. Put separate detections along a row (e.g. table
/// cells) back in left-to-right order, with spaces, not newlines.
fn ordered(mut found: Vec<(Strip, Line)>) -> Recognised {
    found.sort_by(|(a, _), (b, _)| a.y.total_cmp(&b.y));
    let mut rows: Vec<(Strip, Line)> = Vec::new();
    for (strip, line) in found {
        if let Some((prev, row)) = rows.last_mut()
            && (strip.y - prev.y).abs() < 0.45 * strip.height.min(prev.height)
        {
            row.words.extend(line.words);
        } else {
            rows.push((strip, line));
        }
    }
    let lines = rows
        .into_iter()
        .map(|(_, mut line)| {
            line.words
                .sort_by(|a, b| a.rect.left.total_cmp(&b.rect.left));
            line
        })
        .collect();
    Recognised { lines }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_reader_gives_identical_scores_in_two_stages() {
        let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("models");
        let reader = Engine::load(&folder).unwrap().reader;
        for n in [1, 2, 3] {
            let data: Vec<_> = (0..n * 3 * HEIGHT * 160)
                .map(|i| (i % 251) as f32 / 125. - 1.)
                .collect();
            let input = NdTensor::from_data([n, 3, HEIGHT, 160], data);
            let staged = staged_scores(&reader, &input).unwrap();
            let whole: Tensor<f32> = reader
                .run_one(input.view().into(), None)
                .unwrap()
                .try_into()
                .unwrap();
            assert_eq!(staged.shape(), whole.shape());
            assert!(
                staged
                    .iter()
                    .zip(whole.iter())
                    .all(|(a, b)| a.to_bits() == b.to_bits())
            );
        }
    }

    #[test]
    fn both_ends_of_each_row_count_for_tilted_word_height() {
        let mut picture = Bitmap::new(snip_geometry::Size { w: 32, h: 16 });
        for (x, y) in [(4, 5), (21, 5), (12, 7), (6, 11)] {
            picture.bgra[(y * 32 + x) * 4 + 1] = 25;
        }
        picture.bgra[(4 * 32 + 3) * 4] = 24;
        let ink = Ink {
            picture: &picture,
            background: [0; 3],
            columns: vec![true; 30],
        };
        for angle in [-0.1f32, 0., 0.1] {
            let (sin, cos) = angle.sin_cos();
            let strip = Strip {
                x: 16.,
                y: 8.,
                width: 30.,
                height: 14.,
                sin,
                cos,
            };
            let word = ink.word(String::new(), 0, 30, strip).unwrap();
            assert_eq!(
                word.rect,
                RectF {
                    left: 4.,
                    top: 5.,
                    right: 22.,
                    bottom: 12.
                }
            );
            let low = -3. * cos - if sin < 0. { -12. } else { 5. } * sin;
            let high = 3. * cos + 10. * sin;
            assert_eq!(word.height, (sin != 0.).then_some(high - low + 1.));
        }
    }

    #[test]
    fn ink_uses_each_colour_and_skips_right_padding() {
        let picture = Bitmap::new(snip_geometry::Size { w: 5, h: 48 });
        let stride = 8;
        let mut data = vec![0.; HEIGHT * stride * 3];
        for (k, channel) in data.chunks_exact_mut(HEIGHT * stride).enumerate() {
            for row in channel.chunks_exact_mut(stride) {
                row[5..].fill(1.);
            }
            channel[k * stride + k] = -0.14;
            channel[3] = 0.13;
        }
        let ink = Ink::new(&picture, &data, stride, 5);
        assert_eq!(ink.columns, [true, true, true, false, false]);
        assert_eq!(ink.background, [128; 3]);
    }

    #[test]
    fn charged_for_padding_and_finder_work_before_reading() {
        let widths = [80, 120, 1100];
        let batches = plan(widths.into_iter(), 800_000, false).unwrap();
        assert_eq!(batches[3].count, 1);
        assert_eq!(batches[2].count, 2);
        assert_eq!(plan(widths.into_iter(), 80_000, true).unwrap()[3].count, 3);
        let lines = || std::iter::repeat_n(1000, 18);
        assert!(plan(lines(), 500_000, false).is_some());
        assert!(plan(lines(), 900_000, false).is_none());
        assert!(plan(std::iter::repeat_n(400, 18), 900_000, false).is_some());
    }

    #[test]
    fn a_gap_can_end_at_the_last_column() {
        let picture = Bitmap::new(snip_geometry::Size { w: 6, h: 1 });
        let ink = Ink {
            picture: &picture,
            background: [0; 3],
            columns: vec![true, false, true, false, false, false],
        };
        assert_eq!(ink.gap(5, 0, 6), 4);
        assert_eq!(ink.gap(4, 3, 5), 4);
        assert_eq!(ink.gap(6, 6, 6), 6);
    }

    #[test]
    fn blank_separates_repeated_letters_and_keeps_spaces() {
        let mut scores = Vec::new();
        for index in [0, 1, 1, 0, 1, 2, 2, 0, 3] {
            let mut row = [0.; 4];
            row[index] = 1.;
            scores.extend(row);
        }
        assert_eq!(
            decode(&scores, &['\0', 'e', ' ', '!']),
            Some((vec![('e', 12), ('e', 36), (' ', 44), ('!', 68)], 1.))
        );
    }
}
